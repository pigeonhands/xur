//! A program is checked against native signatures written by hand: the
//! checker needs a [`NativeSignatures`], not the runtime's registry.

use std::path::Path;

use xur_resolve::{
    FloatKind, IntKind, ItemIndex, NativeFnDecl, NativeFnId, NativeModule, NativeTypeDecl,
    NativeTypeId, PrimTy, Program,
};
use xur_span::MemoryFileLoader;
use xur_types::{
    BuiltinReceiver, DisplayCx, NativeParam, NativeParameters, NativeSignature, NativeSignatures,
    NativeTy, check_program,
};

const ADD: NativeFnId = NativeFnId(0);
const NAMES: NativeFnId = NativeFnId(1);
const FIND: NativeFnId = NativeFnId(2);
const SCALED: NativeFnId = NativeFnId(3);
const LOG: NativeFnId = NativeFnId(4);
const SUM: NativeFnId = NativeFnId(5);
const SENSOR: NativeTypeId = NativeTypeId(0);

const I64: NativeTy = NativeTy::Prim(PrimTy::Int(IntKind::I64));
const F64: NativeTy = NativeTy::Prim(PrimTy::Float(FloatKind::F64));
const STR: NativeTy = NativeTy::Prim(PrimTy::Str);

/// The native module `host`, known only by what is written here.
struct Host;

impl Host {
    /// What name resolution is told: the names and ids.
    fn modules() -> Vec<NativeModule> {
        let function = |name: &str, id: NativeFnId| NativeFnDecl {
            name: name.to_owned(),
            id,
            param_names: Vec::new(),
        };
        vec![NativeModule {
            name: "host".to_owned(),
            functions: vec![
                function("add", ADD),
                function("names", NAMES),
                function("find", FIND),
                function("log", LOG),
                function("sum", SUM),
            ],
            types: vec![NativeTypeDecl {
                name: "Sensor".to_owned(),
                id: SENSOR,
                functions: vec![function("scaled", SCALED)],
                variants: Vec::new(),
            }],
            ..NativeModule::default()
        }]
    }
}

impl NativeSignatures for Host {
    fn function(&self, function: NativeFnId) -> NativeSignature {
        match function {
            ADD => NativeSignature::typed([("a", I64), ("b", I64)], I64),
            NAMES => NativeSignature::typed::<&str>([], NativeTy::list(STR)),
            // The type is written by name, and found in the function's module.
            FIND => {
                NativeSignature::typed([("name", STR)], NativeTy::option(NativeTy::named("Sensor")))
            }
            SCALED => {
                NativeSignature::typed([("sensor", NativeTy::Native(SENSOR)), ("by", F64)], F64)
            }
            SUM => NativeSignature {
                param_names: vec!["first".to_owned(), "others".to_owned()],
                parameters: NativeParameters::Typed {
                    params: vec![I64, I64],
                    required: 1,
                    receiver_first: false,
                    rest: true,
                    ret: I64,
                },
                return_hint: None,
            },
            LOG => NativeSignature {
                param_names: Vec::new(),
                parameters: NativeParameters::Declared {
                    params: vec![
                        NativeParam {
                            name: "message".to_owned(),
                            ty: STR,
                            optional: false,
                            rest: false,
                        },
                        NativeParam {
                            name: "values".to_owned(),
                            ty: NativeTy::Unknown,
                            optional: false,
                            rest: true,
                        },
                    ],
                    ret: None,
                    inferred_ret: None,
                },
                return_hint: None,
            },
            other => panic!("no native function {other:?}"),
        }
    }

    fn type_name(&self, ty: NativeTypeId) -> String {
        assert_eq!(ty, SENSOR);
        "Sensor".to_owned()
    }

    fn type_named(&self, _name: &str) -> Option<NativeTypeId> {
        None
    }

    fn type_fields(&self, ty: NativeTypeId) -> Option<Vec<String>> {
        (ty == SENSOR).then(|| vec!["level".to_owned()])
    }

    fn type_field(&self, ty: NativeTypeId, name: &str) -> Option<NativeTy> {
        (ty == SENSOR && name == "level").then_some(F64)
    }

    fn type_methods(&self, ty: NativeTypeId) -> Vec<String> {
        assert_eq!(ty, SENSOR);
        vec!["scaled".to_owned()]
    }

    fn type_function(&self, ty: NativeTypeId, name: &str) -> Option<NativeFnId> {
        (ty == SENSOR && name == "scaled").then_some(SCALED)
    }

    fn builtin_method(&self, _receiver: BuiltinReceiver, _name: &str) -> Option<NativeFnId> {
        None
    }

    fn builtin_methods(&self, _receiver: BuiltinReceiver) -> Vec<String> {
        Vec::new()
    }
}

const PRELUDE: &str = "\
pub enum Option<T> { Some(T) None }
pub use Option::Some;
pub use Option::None;
pub enum Result<T, E = str> { Ok(T) Err(E) }
pub use Result::Ok;
pub use Result::Err;
";

/// The types of the variables of `main` in `src`, by name, and the type
/// errors, each as `line: message`.
fn check(src: &str, variables: &[&str]) -> (Vec<String>, Vec<String>) {
    let loader = Box::new(MemoryFileLoader::new([("/main.xur", src)]));
    let (program, diags) = Program::load(
        Path::new("/main.xur"),
        loader,
        Box::new(Host::modules()),
        Some(PRELUDE),
    )
    .expect("the root file exists");
    assert!(diags.is_empty(), "{diags:#?}");
    let items = ItemIndex::new(&program);
    let results = check_program(&program, &items, &Host);

    let resolutions = program.resolutions();
    let cx = DisplayCx {
        resolutions,
        natives: &Host,
    };
    let types = variables
        .iter()
        .map(|variable| {
            let (binding, _) = resolutions
                .local_bindings()
                .find(|(_, name)| name.name.as_str() == *variable)
                .unwrap_or_else(|| panic!("`{variable}` is bound"));
            let ty = results.pat_ty(binding).expect("a variable has a type");
            ty.display(&cx).to_string()
        })
        .collect();
    let source_map = &program.krate.source_map;
    let errors = results
        .diagnostics(&program, &Host, xur_errors::Level::Error)
        .into_iter()
        .map(|diag| {
            let file = source_map.lookup_file(diag.span.start);
            let line = file.line_col(diag.span.start).line;
            format!("{line}: {}", diag.message)
        })
        .collect();
    (types, errors)
}

#[test]
fn a_program_is_checked_against_hand_written_signatures() {
    let (types, errors) = check(
        "fn first(sensor: host::Sensor) {
             let sum = host::add(1, 2);
             let names = host::names();
             let found = host::find(\"door\");
             let level = sensor.level;
             let scaled = sensor.scaled(2.0);
             host::log(\"levels\", level, scaled);
         }
         fn main() {}",
        &["sum", "names", "found", "level", "scaled"],
    );
    assert_eq!(types, ["i64", "[str]", "Option<Sensor>", "f64", "f64"]);
    assert_eq!(errors, Vec::<String>::new());
}

#[test]
fn mistakes_against_hand_written_signatures_are_reported() {
    let (_, errors) = check(
        "fn first(sensor: host::Sensor) {
             host::add(\"one\", 2);
             host::add(1);
             sensor.scaled(\"twice\");
             sensor.gone;
             sensor.reset();
             host::log();
         }
         fn main() {}",
        &[],
    );
    assert_eq!(
        errors,
        [
            "2: expected `i64`, found `str`",
            "3: `host::add` takes 2 arguments but 1 was given",
            "4: expected `f64`, found `str`",
            "5: no field `gone` on `Sensor`",
            "6: no method `reset` on `Sensor`",
            "7: `host::log` takes at least 1 argument but 0 were given",
        ]
    );
}

#[test]
fn a_typed_function_can_take_any_number_of_arguments() {
    let (types, errors) = check(
        "fn main() {
             let one = host::sum(1);
             let many = host::sum(1, 2, 3, 4);
             host::sum();
         }",
        &["one", "many"],
    );
    assert_eq!(types, ["i64", "i64"]);
    assert_eq!(
        errors,
        ["4: `host::sum` takes at least 1 argument but 0 were given"]
    );
}
