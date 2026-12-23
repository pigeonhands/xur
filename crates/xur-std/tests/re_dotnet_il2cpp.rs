//! `std::re::dotnet::il2cpp` from scripts, over a small game built in code:
//! its metadata and binary are made here and handed to the script as bytes.

mod common;

use hao::dotnet::md::streams::tables_stream::{FieldFlags, MethodFlags};
use hao::dotnet::signature::PrimitiveType;
use hao_il2cpp::fixtures::{FixtureType, GameFixture};

/// `data` as a xur `bytes` literal.
fn bytes_literal(data: &[u8]) -> String {
    let mut literal = String::from("b\"");
    for byte in data {
        literal.push_str(&format!("\\x{byte:02x}"));
    }
    literal.push('"');
    literal
}

/// A game with one image, `Game.dll`: a class `Game.Entity` with an `id`
/// field and a virtual `Update`, a class `Game.Player` deriving from it
/// with fields of a primitive, a value and an array type and two methods,
/// and a value type `Game.Vector2` with two `float` fields and a static
/// method.
fn fixture() -> GameFixture {
    let primitive = FixtureType::Primitive;
    let mut fixture = GameFixture::new("Game.dll");
    let entity = fixture.add_class("Game", "Entity");
    let player = fixture.add_class("Game", "Player");
    let vector = fixture.add_value_type("Game", "Vector2");
    fixture.set_base_class(player, entity);

    fixture.add_field(
        entity,
        "id",
        FieldFlags::Public,
        primitive(PrimitiveType::I4),
    );
    fixture.add_method(
        entity,
        "Update",
        MethodFlags::Public | MethodFlags::Virtual,
        primitive(PrimitiveType::Void),
        &[("delta", primitive(PrimitiveType::R4))],
    );

    fixture.add_field(
        player,
        "health",
        FieldFlags::Private,
        primitive(PrimitiveType::I4),
    );
    fixture.add_field(
        player,
        "position",
        FieldFlags::Public,
        FixtureType::ValueType(vector),
    );
    fixture.add_field(
        player,
        "inventory",
        FieldFlags::Public,
        FixtureType::SzArray(Box::new(primitive(PrimitiveType::String))),
    );
    fixture.add_field(
        player,
        "count",
        FieldFlags::Public | FieldFlags::Static,
        primitive(PrimitiveType::I4),
    );
    fixture.add_method(
        player,
        "Heal",
        MethodFlags::Public,
        primitive(PrimitiveType::Void),
        &[("amount", primitive(PrimitiveType::I4))],
    );
    fixture.add_method(
        player,
        "Nearest",
        MethodFlags::Public | MethodFlags::Static,
        FixtureType::Class(player),
        &[
            ("from", FixtureType::ValueType(vector)),
            (
                "found",
                FixtureType::ByReference(Box::new(primitive(PrimitiveType::Boolean))),
            ),
        ],
    );

    fixture.add_field(
        vector,
        "x",
        FieldFlags::Public,
        primitive(PrimitiveType::R4),
    );
    fixture.add_field(
        vector,
        "y",
        FieldFlags::Public,
        primitive(PrimitiveType::R4),
    );
    fixture.add_method(
        vector,
        "Dot",
        MethodFlags::Public | MethodFlags::Static,
        primitive(PrimitiveType::R4),
        &[
            ("left", FixtureType::ValueType(vector)),
            ("right", FixtureType::ValueType(vector)),
        ],
    );
    fixture
}

/// Runs `body` as the statements of a `main` that has the fixture game
/// opened from its bytes as `game`.
fn with_game(body: &str) -> String {
    let fixture = fixture();
    common::output(&format!(
        "use std::io;\nuse std::re::dotnet;\nuse std::re::dotnet::il2cpp;\n\
         fn main() -> Result<()> {{\n    let game = il2cpp::from_bytes({}, {})?;\n\
         {body}\n    Ok(())\n}}",
        bytes_literal(&fixture.metadata_bytes()),
        bytes_literal(&fixture.binary_bytes()),
    ))
}

#[test]
fn a_games_types_are_listed_and_found_with_their_base_types() {
    let printed = with_game(
        r#"    io::println("{}", game.image_names());
    io::println("{}", game.types().map(|ty| ty.full_name()));
    let player = game.find_type("Game.Player").unwrap();
    io::println("{} {} {} {}", player.name(), player.namespace(), player.image_name(), player.base_type_name());
    let vector = game.find_type("Game.Vector2").unwrap();
    io::println("{} {}", vector.base_type_name(), game.find_type("Game.Entity").unwrap().base_type_name());
    io::println("{} {}", game.find_type("Game.Missing").is_none(), player.nested_types().len());
    io::println("{} {}", player.enum_values(), player.interface_names());"#,
    );
    assert_eq!(
        printed,
        "[\"Game.dll\"]\n[\"Game.Entity\", \"Game.Player\", \"Game.Vector2\"]\n\
         Player Game Game.dll Some(\"Game.Entity\")\n\
         None None\ntrue 0\n[] []\n"
    );
}

#[test]
fn a_types_fields_give_their_names_types_and_storage() {
    let printed = with_game(
        r#"    let player = game.find_type("Game.Player").unwrap();
    for field in player.fields() {
        io::println("{} {} static={} {} {}", field.type_name(), field.name(), field.is_static(), field.special_name(), field.constant());
    }
    let x = game.find_type("Game.Vector2").unwrap().find_field("x").unwrap();
    io::println("{} {}", x.type_name(), player.find_field("x").is_none());
    io::println("{}", game.find_type("Game.Entity").unwrap().fields().map(|field| field.name()));"#,
    );
    assert_eq!(
        printed,
        "int health static=false None None\nGame.Vector2 position static=false None None\n\
         string[] inventory static=false None None\nint count static=true None None\n\
         float true\n[\"id\"]\n"
    );
}

#[test]
fn a_types_methods_give_their_signatures_and_code() {
    let printed = with_game(
        r#"    let player = game.find_type("Game.Player").unwrap();
    for method in player.methods() {
        io::println("{} {}({}) static={}", method.return_type(), method.name(), method.parameter_type_names().join(", "), method.is_static());
        io::println("  {}", method.parameter_names());
    }
    // Every method's code is one `ret`, each at its own address.
    let heal = player.find_method("Heal").unwrap().code_address().unwrap();
    let dot = game.find_type("Game.Vector2").unwrap().find_method("Dot").unwrap();
    io::println("{} {}", game.bytes_at(heal, 1), game.bytes_at(dot.code_address().unwrap(), 1));
    io::println("{} {}", heal != dot.code_address().unwrap(), player.find_method("Missing").is_none());
    io::println("{} {}", dot.return_type(), dot.parameter_type_names());"#,
    );
    assert_eq!(
        printed,
        "void Heal(int) static=false\n  [\"amount\"]\n\
         Game.Player Nearest(Game.Vector2, ref bool) static=true\n  [\"from\", \"found\"]\n\
         Some(b\"\\xc3\") Some(b\"\\xc3\")\ntrue true\n\
         float [\"Game.Vector2\", \"Game.Vector2\"]\n"
    );
}

#[test]
fn a_games_declaration_assemblies_hold_its_types() {
    let printed = with_game(
        r#"    let assemblies = game.generate()?;
    io::println("{}", assemblies.map(|assembly| assembly.0));
    let module = assemblies[0].1;
    let player = module.find_type("Game.Player").unwrap();
    io::println("{} {}", player.base_type().map(|base| base.full_name()), player.fields().map(|field| field.name()));
    io::println("{}", player.methods().map(|method| method.name()));
    let vector = module.find_type("Game.Vector2").unwrap();
    io::println("{} {}", vector.fields().map(|field| field.name()), player.find_field("position").unwrap().field_type());
    let back = dotnet::parse(module.write()?)?;
    io::println("{}", back.find_type("Game.Entity").unwrap().find_method("Update").is_some());"#,
    );
    assert_eq!(
        printed,
        "[\"Game.dll\"]\n\
         Some(\"Game.Entity\") [\"health\", \"position\", \"inventory\", \"count\"]\n\
         [\"Heal\", \"Nearest\"]\n\
         [\"x\", \"y\"] ValueType(TypeDef(TypeDef(\"Game.Vector2\")))\ntrue\n"
    );
}

#[test]
fn opening_a_missing_game_is_a_recoverable_error() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() {
    let opened = dotnet::il2cpp::open("/no/such/global-metadata.dat");
    io::println("{}", opened.is_err());
}"#,
    );
    assert_eq!(printed, "true\n");
}

#[test]
fn from_bytes_rejects_bytes_that_are_not_il2cpp_metadata() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() {
    let not_metadata = [0, 1, 2, 3, 4, 5, 6, 7];
    let game = dotnet::il2cpp::from_bytes(not_metadata, not_metadata);
    io::println("{}", game.is_err());
}"#,
    );
    assert_eq!(printed, "true\n");
}

#[test]
fn from_files_rejects_missing_files() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() {
    let game = dotnet::il2cpp::from_files("/no/such/metadata.dat", "/no/such/binary");
    io::println("{}", game.is_err());
}"#,
    );
    assert_eq!(printed, "true\n");
}
