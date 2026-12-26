//! Formatting values, as `{}` does.

use xur_resolve::{PrimTy, RtType};
use xur_runtime::{Pointee, Value, lock};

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
        self.repr_within(value, &mut Vec::new())
    }

    /// `value` as it would be written. `showing` holds the lists and maps (by
    /// address) this value is being shown inside of: lists and maps are
    /// shared and mutable, so one can contain itself, and where it comes up
    /// again inside itself it is shown as `[...]` or `#{...}`.
    fn repr_within(&self, value: &Value, showing: &mut Vec<usize>) -> String {
        fn joined(interp: &Interp<'_>, items: &[Value], showing: &mut Vec<usize>) -> String {
            let items: Vec<_> = items
                .iter()
                .map(|item| interp.repr_within(item, showing))
                .collect();
            items.join(", ")
        }
        match value {
            Value::Unit => "()".to_owned(),
            Value::Bool(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            Value::Float(f) => f.to_string(),
            Value::Str(s) => format!("{s:?}"),
            Value::Tuple(items) if items.len() == 1 => {
                format!("({},)", self.repr_within(&items[0], showing))
            }
            Value::Tuple(items) => format!("({})", joined(self, items, showing)),
            Value::List(list) => {
                let address = std::sync::Arc::as_ptr(list) as usize;
                if showing.contains(&address) {
                    return "[...]".to_owned();
                }
                // Copied out, so the list isn't locked while its items (which
                // may be the list again) are shown.
                let items = lock(list).items.clone();
                showing.push(address);
                let shown = format!("[{}]", joined(self, &items, showing));
                showing.pop();
                shown
            }
            Value::Map(map) => {
                let address = std::sync::Arc::as_ptr(map) as usize;
                if showing.contains(&address) {
                    return "#{...}".to_owned();
                }
                let entries: Vec<_> = map
                    .iter()
                    .map(|entry| (entry.key().value().clone(), entry.value().clone()))
                    .collect();
                showing.push(address);
                let entries: Vec<_> = entries
                    .iter()
                    .map(|(key, value)| {
                        format!(
                            "{}: {}",
                            self.repr_within(key, showing),
                            self.repr_within(value, showing)
                        )
                    })
                    .collect();
                showing.pop();
                format!("#{{{}}}", entries.join(", "))
            }
            Value::Bytes(bytes) => format!("b\"{}\"", lock(bytes).escape_ascii()),
            Value::Ptr(pointer) => format!("0x{:016x}", pointer.address),
            Value::ForeignPtr(foreign) => format!("0x{:016x}", foreign.pointer.address),
            Value::Adt(adt) => {
                let name = self.def_name(adt.ctor);
                if adt.fields.is_empty() {
                    name
                } else if let Some(names) = self.shared.field_names(adt.ctor) {
                    let fields: Vec<_> = names
                        .iter()
                        .zip(&adt.fields)
                        .map(|(name, value)| {
                            format!("{name}: {}", self.repr_within(value, showing))
                        })
                        .collect();
                    format!("{name} {{ {} }}", fields.join(", "))
                } else {
                    format!("{name}({})", joined(self, &adt.fields, showing))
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
                        true => self.repr_within(value, showing),
                        false => format!("{field}: {}", self.repr_within(value, showing)),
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
                            true => self.repr_within(v, showing),
                            false => format!("{f}: {}", self.repr_within(v, showing)),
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
                let ty = self.ctor_facts(adt.ctor).ty;
                let program = self.shared.program();
                format!("`{}`", program.resolutions().definitions().get(ty).name)
            }
            Value::Native(object) => format!("`{}`", self.shared.registry.type_name(object.ty)),
            Value::NativeEnum(ne) => format!("`{}`", self.shared.registry.type_name(ne.object.ty)),
            Value::Record(record) if record.ty.is_some() => {
                let ty = record.ty.map(|ty| self.shared.registry.type_name(ty));
                format!("`{}`", ty.unwrap_or_default())
            }
            Value::List(_) => format!("`{}`", self.type_of(value)),
            Value::Ptr(pointer) if pointer.pointee != Pointee::Unknown => {
                format!("`{}`", self.type_of(value))
            }
            Value::ForeignPtr(foreign) if foreign.pointer.pointee != Pointee::Unknown => {
                format!("`{}` into other memory", self.type_of(value))
            }
            other => other.kind().to_owned(),
        }
    }

    /// The type a pointer says it points at.
    fn pointee_type(&self, pointee: Pointee) -> RtType {
        match pointee {
            Pointee::Unknown => RtType::Any,
            Pointee::Prim(prim) => RtType::Prim(prim),
            Pointee::Struct(def) => RtType::Adt {
                def,
                name: self.shared.program().resolutions().def_path(def),
                args: Vec::new(),
            },
            Pointee::Pointer => RtType::Ptr(Box::new(RtType::Any)),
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
            Value::Ptr(pointer) => RtType::Ptr(Box::new(self.pointee_type(pointer.pointee))),
            Value::ForeignPtr(foreign) => {
                RtType::Ptr(Box::new(self.pointee_type(foreign.pointer.pointee)))
            }
            Value::List(list) => RtType::List(Box::new(match self.list_elem(list) {
                xur_runtime::ListElem::Typed(elem) => (*elem).clone(),
                xur_runtime::ListElem::Unset | xur_runtime::ListElem::Untyped => RtType::Any,
            })),
            Value::Map(_) => RtType::Prim(PrimTy::Map),
            Value::Type(_) => RtType::Prim(PrimTy::Type),
            Value::Tuple(items) => RtType::Tuple(items.iter().map(|v| self.type_of(v)).collect()),
            Value::Adt(adt) => {
                let tdef = self.ctor_facts(adt.ctor).ty;
                let program = self.shared.program();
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
            .definitions()
            .get(def)
            .name
            .to_string()
    }

    fn def_path(&self, def: xur_resolve::DefId) -> String {
        self.shared.program().resolutions().def_path(def)
    }
}
