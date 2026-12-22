//! Creating and loading modules, and the `Module` type's methods.

use std::sync::{Arc, Mutex};

use hao::dotnet::WriterOptions;
use hao::dotnet::il::EmitCall;
use hao::prelude::well_known::*;
use hao::prelude::*;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Nested, OneOf, OptionalArg, Raise, RuntimeError, XurStr};

use super::args::{AnyWellKnownMethod, AssemblyNameArg, TypeNameArg};
use super::resolve;
use super::types::*;
use crate::error_text;

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    // --- module creation / loading ---

    dotnet
        .named_function(
            "new",
            &["name", "kind"],
            |name: XurStr, kind: OptionalArg<XurStr>| -> Raise<DotnetModule> {
                let kind = match kind.0.as_deref() {
                    None | Some("dll") => ModuleKind::Dll,
                    Some("console") | Some("exe") => ModuleKind::Console,
                    Some("windows") => ModuleKind::Windows,
                    Some(other) => {
                        return Raise(Err(RuntimeError::new(format!(
                            "unknown module kind `{other}`; use \"dll\", \"console\" or \"windows\""
                        ))));
                    }
                };
                let module = hao::Module::new(&name, kind, TargetRuntime::NetCore(9));
                Raise(Ok(DotnetModule(Arc::new(Mutex::new(module)))))
            },
        )
        .named_function(
            "open",
            &["path"],
            |path: XurStr| -> Result<DotnetModule, String> {
                hao::Module::from_path(&*path)
                    .map(|module| DotnetModule(Arc::new(Mutex::new(module))))
                    .map_err(error_text)
            },
        )
        .named_function(
            "parse",
            &["bytes"],
            |bytes: Vec<u8>| -> Result<DotnetModule, String> {
                hao::Module::from_bytes(&bytes)
                    .map(|module| DotnetModule(Arc::new(Mutex::new(module))))
                    .map_err(error_text)
            },
        )
        // Parse a PE and attach the debug info from its standalone Portable PDB
        // in one step, so each method body carries its `debug()` (source
        // document, sequence points, local scopes). Equivalent to `parse`
        // followed by `module.attach_pdb`.
        .named_function(
            "parse_with_pdb",
            &["pe", "pdb"],
            |pe: Vec<u8>, pdb: Vec<u8>| -> Result<DotnetModule, String> {
                hao::Module::from_bytes_with_pdb(&pe, &pdb, ModuleLoadOptions::default())
                    .map(|module| DotnetModule(Arc::new(Mutex::new(module))))
                    .map_err(error_text)
            },
        );

    // --- parse/load options ---
    //
    // hao's `ModuleLoadOptions` (Facet-reflected) is exposed directly, so the
    // option set stays in sync with hao. The walk registers it as a reflected
    // record; its builder methods are attached in `register` (after the walk).
    // `load_options()` yields the defaults; `open_with`/`parse_with` take the
    // options by value.

    dotnet.named_function("load_options", &[], || -> ModuleLoadOptions {
        ModuleLoadOptions::default()
    });

    dotnet
        .named_function(
            "open_with",
            &["path", "options"],
            |path: XurStr, options: ModuleLoadOptions| -> Result<DotnetModule, String> {
                hao::Module::from_path_no_resolve_with_options(&*path, options)
                    .map(|module| DotnetModule(Arc::new(Mutex::new(module))))
                    .map_err(error_text)
            },
        )
        .named_function(
            "parse_with",
            &["bytes", "options"],
            |bytes: Vec<u8>, options: ModuleLoadOptions| -> Result<DotnetModule, String> {
                hao::Module::from_bytes_with_options(&bytes, options)
                    .map(|module| DotnetModule(Arc::new(Mutex::new(module))))
                    .map_err(error_text)
            },
        );

    // The result of `module.write_pdb`: the PE bytes and the optional `.pdb`
    // bytes, each read back through an accessor.
    dotnet
        .ty_named::<DotnetWriteOutput>("WriteOutput")
        .method("pe", |o: &DotnetWriteOutput| -> Vec<u8> { o.0.pe.clone() })
        .method("pdb", |o: &DotnetWriteOutput| -> Option<Vec<u8>> {
            o.0.pdb.clone()
        });

    // --- read-only module methods ---

    dotnet
        .ty_named::<DotnetModule>("Module")
        .method("name", |m: &DotnetModule| m.0.lock().unwrap().name())
        .named_method(
            "find_method",
            &["ty", "name"],
            |m: &DotnetModule, ty: OneOf<TypeNameArg>, name: String| -> Option<DotnetMethodEntry> {
                m.0.lock()
                    .unwrap()
                    .find_method(&ty.0.full_name(), &name)
                    .map(DotnetMethodEntry)
            },
        )
        .named_method(
            "find_field",
            &["ty", "name"],
            |m: &DotnetModule, ty: OneOf<TypeNameArg>, name: String| -> Option<DotnetField> {
                m.0.lock()
                    .unwrap()
                    .find_field(&ty.0.full_name(), &name)
                    .map(DotnetField)
            },
        )
        .named_method(
            "resolve_type",
            &["ty"],
            |m: &DotnetModule, ty: OneOf<TypeNameArg>| -> Option<DotnetTypeDef> {
                let (namespace, name) = ty.0.parts();
                m.0.lock()
                    .unwrap()
                    .resolve_type(&namespace, &name)
                    .map(DotnetTypeDef)
            },
        )
        // Takes the module by value (a copy of the handle): the callback is
        // script code that may use this same module value, which a borrowed
        // receiver would keep locked for the whole call.
        .named_function(
            "load_dependencies",
            &["self", "resolve"],
            resolve::load_dependencies,
        )
        .method("runtime_version", |m: &DotnetModule| {
            m.0.lock().unwrap().runtime_version.clone()
        })
        .method("all_types", |m: &DotnetModule| -> Vec<DotnetTypeDef> {
            m.0.lock()
                .unwrap()
                .all_types()
                .into_iter()
                .map(DotnetTypeDef)
                .collect()
        })
        .method(
            "all_methods",
            |m: &DotnetModule| -> Vec<DotnetMethodEntry> {
                m.0.lock()
                    .unwrap()
                    .all_methods()
                    .into_iter()
                    .map(DotnetMethodEntry)
                    .collect()
            },
        )
        .method("all_fields", |m: &DotnetModule| -> Vec<DotnetField> {
            m.0.lock()
                .unwrap()
                .all_fields()
                .into_iter()
                .map(DotnetField)
                .collect()
        })
        .named_method(
            "find_type",
            &["ty"],
            |m: &DotnetModule, ty: OneOf<TypeNameArg>| -> Option<DotnetTypeDef> {
                let (namespace, name) = ty.0.parts();
                m.0.lock()
                    .unwrap()
                    .find_type((namespace.as_str(), name.as_str()))
                    .map(DotnetTypeDef)
            },
        )
        .named_method(
            "find_type_by_full_name",
            &["ty"],
            |m: &DotnetModule, ty: OneOf<TypeNameArg>| -> Option<DotnetTypeDef> {
                m.0.lock()
                    .unwrap()
                    .find_type_by_full_name(&ty.0.full_name())
                    .map(DotnetTypeDef)
            },
        )
        .method("global_type", |m: &DotnetModule| -> Option<DotnetTypeDef> {
            m.0.lock().unwrap().global_type().map(DotnetTypeDef)
        })
        .method("original_image", |m: &DotnetModule| {
            m.0.lock().unwrap().original_image().to_vec()
        })
        .method("to_csharp", |m: &DotnetModule| {
            m.0.lock().unwrap().to_csharp()
        })
        .method("write", |m: &DotnetModule| -> Result<Vec<u8>, String> {
            m.0.lock().unwrap().write().map_err(error_text)
        })
        .named_method(
            "write_to_path",
            &["path"],
            |m: &DotnetModule, path: XurStr| -> Result<(), String> {
                m.0.lock()
                    .unwrap()
                    .write_to_path(&*path)
                    .map_err(error_text)
            },
        )
        // Write the module and, alongside it, a standalone Portable PDB carrying
        // whatever debug info its method bodies hold (see the emitter's
        // `set_document` / `sequence_point`). `pdb_path` is the `.pdb` name
        // recorded in the PE's debug directory. The result's `pdb()` is `None`
        // when no method carried debug info.
        .named_method(
            "write_pdb",
            &["pdb_path"],
            |m: &DotnetModule, pdb_path: XurStr| -> Result<DotnetWriteOutput, String> {
                m.0.lock()
                    .unwrap()
                    .write_with_debug(WriterOptions::default().emit_pdb(&*pdb_path))
                    .map(DotnetWriteOutput)
                    .map_err(error_text)
            },
        )
        // Read debug info from a standalone Portable PDB and attach it to this
        // module's already-loaded methods, filling each body's `debug()`. The
        // PDB's MethodDebugInformation is matched to methods by RID; methods
        // with no debug info (or no loaded body) are left untouched.
        .named_method(
            "attach_pdb",
            &["pdb"],
            |m: &DotnetModule, pdb: Vec<u8>| -> Result<(), String> {
                m.0.lock().unwrap().attach_pdb(&pdb).map_err(error_text)
            },
        )
        .named_method(
            "add_assembly_ref",
            &["assembly"],
            |m: &DotnetModule, assembly: OneOf<AssemblyNameArg>| {
                m.0.lock().unwrap().add_assembly_ref(assembly.0);
            },
        )
        .named_method(
            "import_method",
            &["assembly", "type_name", "method_name", "sig"],
            |m: &DotnetModule,
             assembly: OneOf<AssemblyNameArg>,
             type_name: OneOf<TypeNameArg>,
             method_name: String,
             sig: DotnetMethodSig|
             -> Result<DotnetToken, String> {
                let mut module = m.0.lock().unwrap();
                let ty = module
                    .import_type_from(assembly.0, type_name.0)
                    .map_err(error_text)?;
                module
                    .import_method_on(&ty, &method_name, sig.0)
                    .map_err(error_text)
                    .map(DotnetToken)
            },
        )
        .named_method(
            "corlib_type",
            &["ty"],
            |m: &DotnetModule, ty: OneOf<TypeNameArg>| -> Result<DotnetTypeRef, String> {
                m.0.lock()
                    .unwrap()
                    .corlib_type(ty.0)
                    .map_err(error_text)
                    .map(DotnetTypeRef)
            },
        )
        .named_method(
            "import_well_known_method",
            &["method"],
            |m: &DotnetModule, method: AnyWellKnownMethod| -> Result<DotnetToken, String> {
                m.0.lock()
                    .unwrap()
                    .import_well_known_method(method.0)
                    .map_err(error_text)
                    .map(DotnetToken)
            },
        )
        // A catalog static field (`StringField::Empty`, or the full
        // `WellKnownField::String(..)`), imported for `ldsfld`.
        .named_method(
            "import_well_known_field",
            &["field"],
            |m: &DotnetModule, field: Nested<WellKnownField>| -> Result<DotnetToken, String> {
                m.0.lock()
                    .unwrap()
                    .import_well_known_field(field.0)
                    .map_err(error_text)
                    .map(DotnetToken)
            },
        )
        .named_method(
            // The *instantiated* form of a well-known method: `type_args`
            // instantiate the declaring type (parent becomes a TypeSpec, e.g.
            // `IEnumerable<int>`), `method_args` the method itself (wrapping the
            // result in a MethodSpec, e.g. `AppendFormatted<int>`). Either may be
            // empty. This is the token real generic IL calls through, vs. the open
            // form from `import_well_known_method`.
            "import_well_known_method_generic",
            &["method", "type_args", "method_args"],
            |m: &DotnetModule,
             method: AnyWellKnownMethod,
             type_args: Vec<DotnetTypeSig>,
             method_args: Vec<DotnetTypeSig>|
             -> Result<DotnetToken, String> {
                let type_args: Vec<_> = type_args.into_iter().map(|t| t.0).collect();
                let method_args: Vec<_> = method_args.into_iter().map(|t| t.0).collect();
                m.0.lock()
                    .unwrap()
                    .import_well_known_method_generic(method.0, &type_args, &method_args)
                    .map_err(error_text)
                    .map(DotnetToken)
            },
        )
        .named_method(
            // `generic_type<type_args..>` as a TypeSpec, e.g. `IEnumerable<int>`.
            // `generic_type` is the open generic type (from `corlib_type` /
            // `import_well_known_type`); the result is the parent a call on a member
            // of the instantiated type uses.
            "import_generic_instance",
            &["generic_type", "type_args"],
            |m: &DotnetModule,
             generic_type: DotnetTypeRef,
             type_args: Vec<DotnetTypeSig>|
             -> DotnetTypeRef {
                let type_args: Vec<_> = type_args.into_iter().map(|t| t.0).collect();
                DotnetTypeRef(
                    m.0.lock()
                        .unwrap()
                        .import_generic_instance(generic_type.0, type_args),
                )
            },
        )
        .named_method(
            // `method<type_args..>` as a MethodSpec — the operand a generic-method
            // call uses. `method` must be a method token (from `import_method` /
            // `import_well_known_method` / `import_method_on`).
            "import_method_spec",
            &["method", "type_args"],
            |m: &DotnetModule,
             method: DotnetToken,
             type_args: Vec<DotnetTypeSig>|
             -> Result<DotnetToken, String> {
                let type_args: Vec<_> = type_args.into_iter().map(|t| t.0).collect();
                m.0.lock()
                    .unwrap()
                    .import_method_spec(method.0, type_args)
                    .map_err(error_text)
                    .map(DotnetToken)
            },
        )
        .named_method(
            "import_corlib_method",
            &["ty", "name", "sig"],
            |m: &DotnetModule,
             ty: OneOf<TypeNameArg>,
             name: String,
             sig: DotnetMethodSig|
             -> Result<DotnetToken, String> {
                m.0.lock()
                    .unwrap()
                    .import_corlib_method(ty.0, &name, sig.0)
                    .map_err(error_text)
                    .map(DotnetToken)
            },
        )
        .named_method(
            "import_well_known_type",
            &["ty"],
            |m: &DotnetModule, ty: WellKnown| -> Result<DotnetTypeRef, String> {
                m.0.lock()
                    .unwrap()
                    .import_well_known_type(ty)
                    .map_err(error_text)
                    .map(DotnetTypeRef)
            },
        )
        .named_method(
            // Reference a nested type by name inside an already-imported enclosing
            // type reference (from `corlib_type` / `import_well_known_type`).
            "import_nested_type",
            &["enclosing", "nested_name"],
            |m: &DotnetModule,
             enclosing: DotnetTypeRef,
             nested_name: String|
             -> Result<DotnetTypeRef, String> {
                m.0.lock()
                    .unwrap()
                    .import_nested_type(enclosing.0, &nested_name)
                    .map_err(error_text)
                    .map(DotnetTypeRef)
            },
        )
        .named_method(
            // The resolved `MethodSig` of a well-known method, with named/generic
            // signature types resolved against this module (what the generic import
            // form needs).
            "well_known_method_sig",
            &["method"],
            |m: &DotnetModule, method: AnyWellKnownMethod| -> Result<DotnetMethodSig, String> {
                let mut module = m.0.lock().unwrap();
                method
                    .0
                    .method_sig(&mut module)
                    .map_err(error_text)
                    .map(DotnetMethodSig)
            },
        )
        .named_method(
            // Import a well-known method and emit its call against `emitter` in one
            // step — `call`/`callvirt`/`newobj` is chosen automatically. Arguments
            // (and the receiver, for an instance call) must already be on the stack.
            "emit_well_known_call",
            &["emitter", "method"],
            |m: &DotnetModule,
             emitter: DotnetEmitter,
             method: AnyWellKnownMethod|
             -> Result<(), String> {
                let mut module = m.0.lock().unwrap();
                let mut guard = emitter.0.lock().unwrap();
                let e = guard
                    .as_mut()
                    .ok_or_else(|| "emitter already finished".to_string())?;
                method.0.emit_call(&mut module, e).map_err(error_text)
            },
        )
        .named_method(
            "add_type",
            &["typedef"],
            |m: &DotnetModule, typedef: DotnetTypeDef| {
                m.0.lock().unwrap().types.push(typedef.0);
            },
        )
        .named_method(
            "set_entry_point",
            &["method"],
            |m: &DotnetModule, method: DotnetMethodEntry| {
                m.0.lock().unwrap().entry_point = Some(method.0);
            },
        )
        // Add (or reuse) a reference to a native library, e.g. "kernel32.dll",
        // for use as the scope of a P/Invoke import (see `pinvoke_method`).
        .named_method(
            "add_module_ref",
            &["name"],
            |m: &DotnetModule, name: String| -> DotnetModuleRef {
                DotnetModuleRef(m.0.lock().unwrap().add_module_ref(name))
            },
        );
}
