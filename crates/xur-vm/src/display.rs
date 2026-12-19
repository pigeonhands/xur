//! Formatting values, as `{}` does.

use xur_resolve::{DefKind, PrimTy, RtType};
use xur_runtime::{Value, lock};

use crate::interp::Interp;

impl Interp<'_> {
    /// Formats `value` for display: strings as they are, and everything
    /// else as it would be written, with strings inside quoted.
    pub(crate) fn display_value(&self, value: &Value) -> String {
        match value {
            Value::Str(s) => s.to_string(),
            other => self.repr(other),
        }
    }

    fn repr(&self, value: &Value) -> String {
        let list = |items: &[Value]| {
            let items: Vec<_> = items.iter().map(|item| self.repr(item)).collect();
            items.join(", ")
        };
        match value {
            Value::Unit => "()".to_owned(),
            Value::Bool(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            Value::Float(f) => f.to_string(),
            Value::Str(s) => format!("{s:?}"),
            Value::Tuple(items) if items.len() == 1 => format!("({},)", self.repr(&items[0])),
            Value::Tuple(items) => format!("({})", list(items)),
            Value::List(items) => format!("[{}]", list(&lock(items))),
            Value::Map(map) => {
                let entries: Vec<_> = map
                    .iter()
                    .map(|entry| {
                        format!(
                            "{}: {}",
                            self.repr(&entry.key().0),
                            self.repr(entry.value())
                        )
                    })
                    .collect();
                format!("#{{{}}}", entries.join(", "))
            }
            Value::Bytes(bytes) => format!("b\"{}\"", lock(bytes).escape_ascii()),
            Value::Ptr(addr) => format!("0x{addr:016x}"),
            Value::Adt(adt) => {
                let name = self.def_name(adt.ctor);
                if adt.fields.is_empty() {
                    name
                } else if let Some(names) = self.shared.field_names(adt.ctor) {
                    let fields: Vec<_> = names
                        .iter()
                        .zip(&adt.fields)
                        .map(|(name, value)| format!("{name}: {}", self.repr(value)))
                        .collect();
                    format!("{name} {{ {} }}", fields.join(", "))
                } else {
                    format!("{name}({})", list(&adt.fields))
                }
            }
            Value::Record(record) => {
                let registry = &self.shared.registry;
                let name = match (record.ty, record.variant) {
                    (Some(ty), Some(variant)) => format!("{}::{variant}", registry.type_name(ty)),
                    (Some(ty), None) => registry.type_name(ty),
                    (None, Some(variant)) => variant.to_string(),
                    (None, None) => String::new(),
                };
                let is_tuple = record
                    .fields
                    .iter()
                    .enumerate()
                    .all(|(i, (field, _))| field.as_str() == i.to_string());
                let fields: Vec<_> = record
                    .fields
                    .iter()
                    .map(|(field, value)| match is_tuple {
                        true => self.repr(value),
                        false => format!("{field}: {}", self.repr(value)),
                    })
                    .collect();
                match (name.is_empty(), fields.is_empty(), is_tuple) {
                    (false, true, _) => name,
                    (false, false, true) => format!("{name}({})", fields.join(", ")),
                    (false, false, false) => format!("{name} {{ {} }}", fields.join(", ")),
                    (true, _, _) => format!("{{ {} }}", fields.join(", ")),
                }
            }
            Value::Native(object) => self.shared.registry.display(object),
            Value::NativeEnum(ne) => {
                let registry = &self.shared.registry;
                let name = format!("{}::{}", registry.type_name(ne.object.ty), ne.variant);
                if ne.fields.is_empty() {
                    name
                } else {
                    let is_tuple = ne
                        .fields
                        .iter()
                        .enumerate()
                        .all(|(i, (f, _))| f.as_str() == i.to_string());
                    let fields: Vec<_> = ne
                        .fields
                        .iter()
                        .map(|(f, v)| match is_tuple {
                            true => self.repr(v),
                            false => format!("{f}: {}", self.repr(v)),
                        })
                        .collect();
                    if is_tuple {
                        format!("{name}({})", fields.join(", "))
                    } else {
                        format!("{name} {{ {} }}", fields.join(", "))
                    }
                }
            }
            Value::Fn(def) | Value::Ctor(def) => format!("<fn {}>", self.def_path(*def)),
            Value::NativeFn(id) => format!("<fn {}>", self.shared.registry.function(*id).name),
            Value::Closure(_) => "<closure>".to_owned(),
            Value::Module(def) => format!("<module {}>", self.def_path(*def)),
            Value::Iterator(_) => "<iterator>".to_owned(),
            Value::Range(range) => {
                let bound = |b: &Option<i64>| b.map(|b| b.to_string()).unwrap_or_default();
                let op = if range.inclusive { "..=" } else { ".." };
                format!("{}{op}{}", bound(&range.start), bound(&range.end))
            }
            Value::Type(ty) => ty.to_string(),
        }
    }

    /// The name of `value`'s type, for messages: `Shape`, `list`, ...
    pub(crate) fn describe_type(&self, value: &Value) -> String {
        match value {
            Value::Adt(adt) => {
                let program = self.shared.program();
                let defs = &program.resolutions().defs;
                let def = defs.get(adt.ctor);
                let ty = match def.kind {
                    DefKind::Variant => def.parent.map_or(def.name, |parent| defs.get(parent).name),
                    _ => def.name,
                };
                format!("`{ty}`")
            }
            Value::Native(object) => format!("`{}`", self.shared.registry.type_name(object.ty)),
            Value::NativeEnum(ne) => format!("`{}`", self.shared.registry.type_name(ne.object.ty)),
            Value::Record(record) if record.ty.is_some() => {
                let ty = record.ty.map(|ty| self.shared.registry.type_name(ty));
                format!("`{}`", ty.unwrap_or_default())
            }
            Value::List(_) => format!("`{}`", self.type_of(value)),
            other => other.kind().to_owned(),
        }
    }

    /// The runtime type of `value` as an [`RtType`], preserving int/float width.
    pub(crate) fn type_of(&self, value: &Value) -> RtType {
        match value {
            Value::Unit => RtType::Unit,
            Value::Bool(_) => RtType::Prim(PrimTy::Bool),
            Value::Int(i) => i.rt_type(),
            Value::Float(f) => f.rt_type(),
            Value::Str(_) => RtType::Prim(PrimTy::Str),
            Value::Bytes(_) => RtType::Prim(PrimTy::Bytes),
            Value::Ptr(_) => RtType::Ptr,
            Value::List(list) => RtType::List(Box::new(match self.list_elem(list) {
                xur_runtime::ListElem::Typed(elem) => (*elem).clone(),
                xur_runtime::ListElem::Unset | xur_runtime::ListElem::Untyped => RtType::Any,
            })),
            Value::Map(_) => RtType::Prim(PrimTy::Map),
            Value::Type(_) => RtType::Prim(PrimTy::Type),
            Value::Tuple(items) => RtType::Tuple(items.iter().map(|v| self.type_of(v)).collect()),
            Value::Adt(adt) => {
                let program = self.shared.program();
                let defs = &program.resolutions().defs;
                let def = defs.get(adt.ctor);
                let tdef = match def.kind {
                    DefKind::Variant => def.parent.unwrap_or(adt.ctor),
                    _ => adt.ctor,
                };
                RtType::Adt {
                    def: tdef,
                    name: program.resolutions().def_path(tdef),
                    args: Vec::new(),
                }
            }
            Value::Native(o) => RtType::Native {
                id: o.ty,
                name: self.shared.registry.type_name(o.ty),
            },
            Value::NativeEnum(ne) => RtType::Native {
                id: ne.object.ty,
                name: self.shared.registry.type_name(ne.object.ty),
            },
            Value::Record(r) => match r.ty {
                Some(ty) => RtType::Native {
                    id: ty,
                    name: self.shared.registry.type_name(ty),
                },
                None => RtType::Prim(PrimTy::Record),
            },
            _ => RtType::Any,
        }
    }

    fn def_name(&self, def: xur_resolve::DefId) -> String {
        self.shared
            .program()
            .resolutions()
            .defs
            .get(def)
            .name
            .to_string()
    }

    fn def_path(&self, def: xur_resolve::DefId) -> String {
        self.shared.program().resolutions().def_path(def)
    }
}
