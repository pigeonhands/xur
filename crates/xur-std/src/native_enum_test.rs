use facet::Facet;
use xur_runtime::Registry;

#[derive(Facet, Clone)]
#[repr(C)]
#[allow(dead_code)]
enum TyEnum {
    Alpha,
    Beta(String),
    Gamma(i64),
}

impl std::fmt::Display for TyEnum {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TyEnum")
    }
}

#[derive(Facet)]
#[repr(C)]
#[allow(dead_code)]
enum ShapeEnum {
    Alpha,
    Beta(String),
    Gamma(i64),
}

#[derive(Facet, Clone)]
#[allow(dead_code)]
struct TyStruct {
    x: i64,
    label: String,
}

#[derive(Facet, Clone)]
#[allow(dead_code)]
struct ShapeStruct {
    x: i64,
    label: String,
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::test::native_enum", |m| {
        // A method on a reflected enum held natively (`TyEnum` is `Clone`, so
        // it lives as `Value::NativeEnum`) — dispatches via the enum's
        // `type_function`, receiver read from the live value.
        m.ty::<TyEnum>().method("tag", |e: &TyEnum| -> String {
            match e {
                TyEnum::Alpha => "alpha".to_owned(),
                TyEnum::Beta(_) => "beta".to_owned(),
                TyEnum::Gamma(_) => "gamma".to_owned(),
            }
        });
        // `ShapeEnum` is not `Clone`, so it is registered by shape.
        m.reflect_type(ShapeEnum::SHAPE.type_identifier, ShapeEnum::SHAPE);
        m.ty::<TyStruct>();
        m.reflect_type(ShapeStruct::SHAPE.type_identifier, ShapeStruct::SHAPE);

        m.function("ty_alpha", || -> TyEnum { TyEnum::Alpha });
        m.named_function("ty_beta", &["s"], |s: String| -> TyEnum { TyEnum::Beta(s) });
        m.named_function("ty_gamma", &["n"], |n: i64| -> TyEnum { TyEnum::Gamma(n) });

        m.function("shape_alpha", || -> ShapeEnum { ShapeEnum::Alpha });
        m.named_function("shape_beta", &["s"], |s: String| -> ShapeEnum {
            ShapeEnum::Beta(s)
        });
        m.named_function("shape_gamma", &["n"], |n: i64| -> ShapeEnum {
            ShapeEnum::Gamma(n)
        });
    });
}
