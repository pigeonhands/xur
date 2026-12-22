//! The registry as name resolution sees it, and the functions every enum
//! defined in Xur gets.

use std::sync::Arc;

use xur_resolve::{
    AttrError, AttrInput, AttributeKind, DefId, NativeFnDecl, NativeModule, NativeProvider,
    macros::MacroExpander,
};

use super::{Context, ModuleBuilder, NativeFn, Registry};
use crate::{RunResult, RuntimeError, Value};

impl NativeProvider for Registry {
    fn modules(&self) -> Vec<NativeModule> {
        self.decls()
    }

    fn expand(&self, path: &[String]) -> NativeModule {
        Registry::expand(self, path)
    }

    fn macro_expander(&self, path: &[&str]) -> Option<Arc<dyn MacroExpander>> {
        if path.is_empty() {
            return None;
        }
        let (module_path, macro_name) = path.split_at(path.len() - 1);
        let macro_name = macro_name[0];

        // Walk the module tree, expanding lazy modules along the way.
        // Each lock is acquired and released before the next to avoid
        // deadlocking when a lazy init needs a write lock.
        let mut module: Option<usize> = None;
        for name in module_path {
            let idx = {
                let inner = self.read();
                let siblings = match module {
                    Some(parent) => &inner.modules[parent].children,
                    None => &inner.roots,
                };
                siblings
                    .iter()
                    .find(|&&m| inner.modules[m].name == *name)
                    .copied()?
            };

            let init = self.write().modules[idx].init.take();
            if let Some(init) = init {
                init(&mut ModuleBuilder::new(self, idx));
            }
            module = Some(idx);
        }

        let parent = module?;
        self.read().modules[parent].macros.get(macro_name).cloned()
    }

    fn attribute_kind(&self, path: &[&str]) -> Option<AttributeKind> {
        let name = *path.last()?;
        let inner = self.read();
        inner
            .modules
            .iter()
            .find_map(|m| m.attributes.get(name).map(|spec| spec.kind))
    }

    fn parse_attribute(
        &self,
        path: &[&str],
        input: &AttrInput,
    ) -> Option<Result<Arc<dyn std::any::Any + Send + Sync>, AttrError>> {
        let name = *path.last()?;
        // Clone the parser so the lock is released before parsing.
        let parse = {
            let inner = self.read();
            inner
                .modules
                .iter()
                .find_map(|m| m.attributes.get(name).map(|spec| spec.parse.clone()))?
        };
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
