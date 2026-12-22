//! What native functions can ask of the interpreter.

use std::path::Path;
use std::sync::{Arc, PoisonError};
use std::thread::{self, JoinHandle};

use xur_bytecode::Function;
use xur_resolve::{DefId, LangItems};
use xur_runtime::convert::ConvertCx;
use xur_runtime::{
    AdtInfo, Context, FnInfo, Registry, RunResult, RuntimeError, RuntimeErrorKind, TypeRef, Value,
    lock,
};
use xur_span::{Span, Symbol};

use crate::interp::Interp;

impl ConvertCx for Interp<'_> {
    fn lang(&self) -> &LangItems {
        &self.shared.lang
    }

    fn registry(&self) -> &Registry {
        &self.shared.registry
    }

    fn call_handle(&self) -> Option<std::sync::Arc<dyn xur_runtime::convert::CallHandle>> {
        let shared = std::sync::Arc::clone(self.shared);
        let handle: std::sync::Arc<dyn xur_runtime::convert::CallHandle> = shared;
        Some(handle)
    }

    fn type_args(&self) -> &[TypeRef] {
        &self.native_type_args
    }

    fn describe_span(&self, span: Span) -> String {
        self.shared.describe_span(span)
    }
}

impl Context for Interp<'_> {
    /// Loads a module at runtime. A relative path is relative to the file
    /// of the module whose code is running.
    fn import(&mut self, path: &str) -> RunResult<Value> {
        let path = {
            let program = self.shared.program();
            let dir = self
                .module
                .and_then(|module| program.krate.module(module).path.parent())
                .unwrap_or(Path::new(""))
                .to_owned();
            // A directory names its `lib.xur`, as the program's loader
            // sees directories.
            program.module_file(&dir.join(path))
        };
        let import = self.shared.program_mut().import(&path).map_err(|error| {
            RuntimeError::of_kind(
                RuntimeErrorKind::Import,
                format!("couldn't import `{}`: {error}", path.display()),
            )
        })?;
        let program = self.shared.program();
        if import.newly_loaded {
            self.shared
                .items
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .update(&program);
        }
        // A module with errors stays loaded, and every import of it fails:
        // the errors are reported once, when it is loaded.
        if !import.diags.is_empty() {
            if import.newly_loaded {
                lock(&self.shared.diags).extend(import.diags);
            }
            return Err(RuntimeError::of_kind(
                RuntimeErrorKind::Import,
                format!("couldn't import `{}` because it has errors", path.display()),
            ));
        }
        Ok(Value::Module(
            program.resolutions().module_defs[import.module.0],
        ))
    }

    fn display(&self, value: &Value) -> String {
        self.display_value(value)
    }

    fn call(&mut self, callee: &Value, args: &[Value]) -> RunResult<Value> {
        self.call_value(callee, args, Vec::new(), Span::default())
    }

    /// Runs `f` on a new thread, with its own interpreter over the shared
    /// program.
    fn spawn(&mut self, f: Value) -> RunResult<JoinHandle<RunResult<Value>>> {
        let shared = Arc::clone(self.shared);
        let module = self.module;
        thread::Builder::new()
            .stack_size(crate::THREAD_STACK_SIZE)
            .spawn(move || {
                let mut interp = Interp::new(&shared);
                interp.module = module;
                interp.call_value(&f, &[], Vec::new(), Span::default())
            })
            .map_err(|error| RuntimeError::new(format!("couldn't spawn a thread: {error}")))
    }

    fn print(&mut self, text: &str) -> RunResult<()> {
        lock(&self.shared.stdout)
            .write_all(text.as_bytes())
            .map_err(|error| RuntimeError::new(format!("couldn't write to stdout: {error}")))
    }

    fn eprint(&mut self, text: &str) -> RunResult<()> {
        lock(&self.shared.stderr)
            .write_all(text.as_bytes())
            .map_err(|error| RuntimeError::new(format!("couldn't write to stderr: {error}")))
    }

    fn describe_type(&self, value: &Value) -> String {
        Interp::describe_type(self, value)
    }

    fn admit(
        &self,
        list: &std::sync::Arc<std::sync::Mutex<xur_runtime::ListData>>,
        item: Value,
    ) -> RunResult<Value> {
        Interp::admit(self, list, item)
    }

    fn type_of(&self, value: &Value) -> xur_resolve::RtType {
        Interp::type_of(self, value)
    }

    fn adt_info(&self, def: DefId) -> Option<AdtInfo> {
        Interp::adt_info(self, def)
    }

    fn methods(&self, value: &Value) -> Vec<String> {
        self.methods_of(value)
    }

    fn field(&mut self, value: &Value, name: &str) -> RunResult<Value> {
        Interp::field(self, value, Symbol::intern(name))
    }

    fn set_field(&mut self, value: &Value, name: &str, new: Value) -> RunResult<Value> {
        Interp::set_field(self, value, Symbol::intern(name), new)
    }

    fn call_method(&mut self, receiver: Value, name: &str, args: &[Value]) -> RunResult<Value> {
        Interp::call_method(
            self,
            receiver,
            Symbol::intern(name),
            args,
            Vec::new(),
            Span::default(),
        )
    }

    fn try_cast(&self, value: &Value, target: DefId) -> RunResult<Value> {
        let program = self.shared.program();
        let name = program.resolutions().def_path(target);
        let ty = xur_bytecode::RtType::Adt {
            def: target,
            name,
            args: Vec::new(),
        };
        match self.check_type(value, &ty)? {
            Some(coerced) => Ok(coerced),
            None => Ok(value.clone()),
        }
    }

    fn repr_value(&self, def: DefId) -> Option<i64> {
        self.shared
            .program()
            .resolutions()
            .repr_values
            .get(&def)
            .copied()
    }

    fn shared_handle(&self) -> Option<Box<dyn std::any::Any + Send + Sync>> {
        Some(Box::new(crate::SharedHandle(Arc::clone(self.shared))))
    }

    fn def_name(&self, def: DefId) -> Option<String> {
        Some(
            self.shared
                .program()
                .resolutions()
                .defs
                .get(def)
                .name
                .to_string(),
        )
    }

    fn enum_variants(&self, def: DefId) -> Vec<(String, DefId, bool)> {
        use xur_resolve::{DefKind, Namespace, Res};
        let program = self.shared.program();
        let resolutions = program.resolutions();
        let mut variants: Vec<_> = resolutions
            .scope_entries(def, Namespace::Value)
            .into_iter()
            .filter_map(|(name, res)| match res {
                Res::Def(DefKind::Variant | DefKind::NativeVariant(_), vdef) => {
                    let has_fields = self
                        .adt_info(vdef)
                        .map(|info| !info.fields.is_empty())
                        .unwrap_or(false);
                    Some((name.to_string(), vdef, has_fields))
                }
                _ => None,
            })
            .collect();
        variants.sort_by_key(|(_, vdef, _)| *vdef);
        variants
    }

    fn fn_info(&self, value: &Value) -> Option<FnInfo> {
        match value {
            Value::Fn(def) => {
                let function = self.shared.code(*def).ok()?;
                Some(FnInfo {
                    name: function.name.clone(),
                    param_count: function.params as usize,
                    param_names: function
                        .param_names
                        .iter()
                        .map(|n| n.map(|s| s.to_string()))
                        .collect(),
                    param_types: function.param_types.clone(),
                    return_type: function.ret_type.clone(),
                })
            }
            Value::Closure(closure) => {
                let function = Arc::clone(&closure.code).downcast::<Function>().ok()?;
                Some(FnInfo {
                    name: function.name.clone(),
                    param_count: function.params as usize,
                    param_names: function
                        .param_names
                        .iter()
                        .map(|n| n.map(|s| s.to_string()))
                        .collect(),
                    param_types: function.param_types.clone(),
                    return_type: function.ret_type.clone(),
                })
            }
            Value::NativeFn(id) => {
                let nf = self.shared.registry.function(*id);
                let param_count = nf.signature.as_ref().map_or(0, |s| s.params.len());
                Some(FnInfo {
                    name: nf.name.clone(),
                    param_count,
                    param_names: Vec::new(),
                    param_types: Vec::new(),
                    return_type: None,
                })
            }
            Value::Ctor(def) => {
                let info = Interp::adt_info(self, *def)?;
                Some(FnInfo {
                    name: info.name,
                    param_count: info.fields.len(),
                    param_names: info
                        .fields
                        .iter()
                        .map(|f| f.name.map(|s| s.to_string()))
                        .collect(),
                    param_types: Vec::new(),
                    return_type: None,
                })
            }
            _ => None,
        }
    }
}
