//! The registry as name resolution sees it, and the functions every enum
//! defined in Xur gets.

use std::sync::Arc;

use xur_resolve::{
    AttrError, AttrInput, AttributeKind, DefId, NativeFnDecl, NativeModule, NativeProvider,
    macros::MacroExpander,
};

use super::attribute::AttributeSpec;
use super::{Context, ModuleBuilder, NativeFn, Registry};
use crate::{RunResult, RuntimeError, Value};

impl Registry {
    /// The module `path` names, with the contents of each lazy module on the
    /// way (and of the module itself) registered. `None` if there is no such
    /// module, or `path` is empty.
    pub(super) fn expanded_module(&self, path: &[&str]) -> Option<usize> {
        let mut module: Option<usize> = None;
        for name in path {
            // Each lock is released before the next is taken: a lazy module's
            // initializer registers through the builder, which locks.
            let found = {
                let inner = self.read();
                let siblings = match module {
                    Some(parent) => &inner.modules[parent].children,
                    None => &inner.roots,
                };
                siblings
                    .iter()
                    .copied()
                    .find(|&sibling| inner.modules[sibling].name == *name)?
            };
            let pending = self.read().modules[found].init.is_some();
            if pending {
                let init = self.write().modules[found].init.take();
                if let Some(init) = init {
                    init(&mut ModuleBuilder::new(self, found));
                }
            }
            module = Some(found);
        }
        module
    }

    /// Reads the attribute `path` names. A path of several segments names
    /// the attribute's module and then the attribute; a bare name is the
    /// first attribute registered under it, in whichever module.
    fn attribute<R>(&self, path: &[&str], read: impl FnOnce(&AttributeSpec) -> R) -> Option<R> {
        let (name, module_path) = path.split_last()?;
        let module = if module_path.is_empty() {
            *self.read().attribute_modules.get(*name)?
        } else {
            self.expanded_module(module_path)?
        };
        self.read().modules[module].attributes.get(*name).map(read)
    }
}

impl NativeProvider for Registry {
    fn modules(&self) -> Vec<NativeModule> {
        self.decls()
    }

    fn expand(&self, path: &[String]) -> NativeModule {
        Registry::expand(self, path)
    }

    fn macro_expander(&self, path: &[&str]) -> Option<Arc<dyn MacroExpander>> {
        let (macro_name, module_path) = path.split_last()?;
        let module = self.expanded_module(module_path)?;
        self.read().modules[module].macros.get(*macro_name).cloned()
    }

    fn attribute_kind(&self, path: &[&str]) -> Option<AttributeKind> {
        self.attribute(path, |spec| spec.kind)
    }

    fn parse_attribute(
        &self,
        path: &[&str],
        input: &AttrInput,
    ) -> Option<Result<Arc<dyn std::any::Any + Send + Sync>, AttrError>> {
        // The parser is cloned out, so the registry isn't locked while it runs.
        let parse = self.attribute(path, |spec| Arc::clone(&spec.parse))?;
        Some(parse(input))
    }

    fn register_enum_builtins(&self, enum_def: DefId) -> Vec<NativeFnDecl> {
        if let Some(registered) = self.read().enum_builtins.get(&enum_def) {
            return registered.clone();
        }
        let mut inner = self.write();
        // Another thread may have registered them since the check above.
        if let Some(registered) = inner.enum_builtins.get(&enum_def) {
            return registered.clone();
        }
        let builtins: [(&str, &[&str], EnumBuiltin); 3] = [
            ("from_str", &["name"], enum_from_str),
            ("len", &[], enum_len),
            ("values", &[], enum_values),
        ];
        let decls: Vec<_> = builtins
            .into_iter()
            .map(|(name, params, builtin)| {
                let params = params.iter().map(|param| (*param).to_owned()).collect();
                let call = Box::new(move |cx: &mut dyn Context, args: &[Value]| {
                    builtin(cx, enum_def, args)
                });
                inner.add_fn(NativeFn::new(name, None, params, call))
            })
            .collect();
        inner.enum_builtins.insert(enum_def, decls.clone());
        decls
    }
}

/// One of the functions every enum has, given the enum it is called for.
type EnumBuiltin = fn(&mut dyn Context, DefId, &[Value]) -> RunResult<Value>;

fn enum_from_str(cx: &mut dyn Context, enum_def: DefId, args: &[Value]) -> RunResult<Value> {
    let [Value::Str(name)] = args else {
        return Err(RuntimeError::new("`from_str` takes a string"));
    };
    let lang = cx.lang();
    for (vname, vdef, has_fields) in cx.enum_variants(enum_def) {
        if vname == name.as_ref() && !has_fields {
            return Ok(Value::adt(lang.some, vec![Value::adt(vdef, vec![])]));
        }
    }
    Ok(Value::adt(lang.none, vec![]))
}

fn enum_len(cx: &mut dyn Context, enum_def: DefId, args: &[Value]) -> RunResult<Value> {
    if !args.is_empty() {
        return Err(RuntimeError::new("`len` takes no arguments"));
    }
    Ok(Value::int(cx.enum_variants(enum_def).len() as i64))
}

fn enum_values(cx: &mut dyn Context, enum_def: DefId, args: &[Value]) -> RunResult<Value> {
    if !args.is_empty() {
        return Err(RuntimeError::new("`values` takes no arguments"));
    }
    let values: Vec<Value> = cx
        .enum_variants(enum_def)
        .into_iter()
        .filter(|(_, _, has_fields)| !has_fields)
        .map(|(_, vdef, _)| Value::adt(vdef, vec![]))
        .collect();
    Ok(Value::list(values))
}
