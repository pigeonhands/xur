//! Methods of maps (`#{k: v}`), which are shared and change in place.

use std::sync::Arc;

use dashmap::DashMap;
use xur_runtime::registry::{RawSig, XurType};
use xur_runtime::{BuiltinType, MapKey, Registry, RunResult, RuntimeError, TypeDesc, Value};

use crate::option;

type Map = Arc<DashMap<MapKey, Value>>;

pub(crate) fn register(registry: &Registry) {
    registry
        .builtin(BuiltinType::Map)
        .raw_method_sig(
            "len",
            RawSig::new().returns(TypeDesc::of::<i64>()),
            |_, args| {
                let (map, []) = receiver(args)? else {
                    return arity(0);
                };
                Ok(Value::int(map.len() as i64))
            },
        )
        .raw_method_sig(
            "is_empty",
            RawSig::new().returns(TypeDesc::of::<bool>()),
            |_, args| {
                let (map, []) = receiver(args)? else {
                    return arity(0);
                };
                Ok(Value::Bool(map.is_empty()))
            },
        )
        .raw_method_sig(
            "get",
            RawSig::new()
                .param("key", TypeDesc::K)
                .returns(TypeDesc::option(TypeDesc::V)),
            |cx, args| {
                let (map, [key]) = receiver(args)? else {
                    return arity(1);
                };
                let k = MapKey::new(key.clone())?;
                Ok(option(cx, map.get(&k).map(|v| v.value().clone())))
            },
        )
        .raw_method_sig(
            "contains_key",
            RawSig::new()
                .param("key", TypeDesc::K)
                .returns(TypeDesc::of::<bool>()),
            |_, args| {
                let (map, [key]) = receiver(args)? else {
                    return arity(1);
                };
                Ok(Value::Bool(map.contains_key(&MapKey::new(key.clone())?)))
            },
        )
        .raw_method_sig(
            "insert",
            RawSig::new()
                .param("key", TypeDesc::K)
                .param("value", TypeDesc::V),
            |_, args| {
                let (map, [key, value]) = receiver(args)? else {
                    return arity(2);
                };
                map.insert(MapKey::new(key.clone())?, value.clone());
                Ok(Value::Unit)
            },
        )
        .raw_method_sig(
            "remove",
            RawSig::new()
                .param("key", TypeDesc::K)
                .returns(TypeDesc::option(TypeDesc::V)),
            |cx, args| {
                let (map, [key]) = receiver(args)? else {
                    return arity(1);
                };
                let removed = map.remove(&MapKey::new(key.clone())?).map(|(_, v)| v);
                Ok(option(cx, removed))
            },
        )
        .raw_method_sig(
            "keys",
            RawSig::new()
                .returns(TypeDesc::list(TypeDesc::K))
                .lsp(XurType::LIST),
            |_, args| {
                let (map, []) = receiver(args)? else {
                    return arity(0);
                };
                let keys: Vec<Value> = map
                    .iter()
                    .map(|entry| entry.key().value().clone())
                    .collect();
                Ok(Value::list(keys))
            },
        )
        .raw_method_sig(
            "values",
            RawSig::new()
                .returns(TypeDesc::list(TypeDesc::V))
                .lsp(XurType::LIST),
            |_, args| {
                let (map, []) = receiver(args)? else {
                    return arity(0);
                };
                let values: Vec<Value> = map.iter().map(|entry| entry.value().clone()).collect();
                Ok(Value::list(values))
            },
        )
        .raw_method_sig(
            "entries",
            RawSig::new()
                .returns(TypeDesc::list(TypeDesc::tuple([TypeDesc::K, TypeDesc::V])))
                .lsp(XurType::LIST),
            |_, args| {
                let (map, []) = receiver(args)? else {
                    return arity(0);
                };
                let entries: Vec<Value> = map
                    .iter()
                    .map(|entry| {
                        Value::tuple(vec![entry.key().value().clone(), entry.value().clone()])
                    })
                    .collect();
                Ok(Value::list(entries))
            },
        )
        .raw_method_sig("clear", RawSig::new(), |_, args| {
            let (map, []) = receiver(args)? else {
                return arity(0);
            };
            map.clear();
            Ok(Value::Unit)
        });
}

fn receiver(args: &[Value]) -> RunResult<(&Map, &[Value])> {
    match args {
        [Value::Map(map), rest @ ..] => Ok((map, rest)),
        _ => Err(RuntimeError::new("expected a map")),
    }
}

fn arity(expected: usize) -> RunResult<Value> {
    Err(RuntimeError::new(format!(
        "expected {expected} argument(s)"
    )))
}
