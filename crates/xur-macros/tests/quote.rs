//! Behavioural tests for `xur_quote!`. A proc-macro can't be invoked from its own
//! crate, so this lives in a `tests/` integration crate. It defines a local
//! `ToXur`/`Str` shim mirroring the real one in `xur_resolve::macros` (which this
//! crate can't depend on — that would be a cycle).

use xur_macros::xur_quote;

trait ToXur {
    fn to_xur(&self, out: &mut String);
}
impl ToXur for str {
    fn to_xur(&self, o: &mut String) {
        o.push_str(self)
    }
}
impl ToXur for String {
    fn to_xur(&self, o: &mut String) {
        o.push_str(self)
    }
}
impl<T: ToXur + ?Sized> ToXur for &T {
    fn to_xur(&self, o: &mut String) {
        (**self).to_xur(o)
    }
}
/// Emits a quoted, escaped xur string literal — mirrors the real `Str`.
struct Str<S: AsRef<str>>(S);
impl<S: AsRef<str>> ToXur for Str<S> {
    fn to_xur(&self, o: &mut String) {
        o.push('"');
        for c in self.0.as_ref().chars() {
            if c == '"' || c == '\\' {
                o.push('\\');
            }
            o.push(c);
        }
        o.push('"');
    }
}

/// Collapse runs of whitespace to single spaces and trim, so assertions test
/// tokens + order + interpolation without being brittle about exact spacing.
fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn literal_roundtrips_operators_and_records() {
    // `::`, `->`, and xur's `@{ }` record syntax must survive the tokenizer.
    let s = xur_quote! {
        fn f() -> @ {
            a::b::c
            @{ x: 1, y: 2 }
        }
    };
    assert_eq!(norm(&s), "fn f() -> @ { a::b::c @{ x: 1, y: 2 } }");
}

#[test]
fn attributes_and_map_literals_pass_through() {
    let name = "Health";
    let key = Str("armor");
    let s = xur_quote! {
        #![disable_jit]
        #[repr(u8)]
        #[derive(Debug)]
        enum #name { Low, High }
        fn defaults() {
            let plain = #{ "health": 100 };
            #{ #key: 0, "tags": #{} }
        }
    };
    let without_spaces: String = s.split_whitespace().collect();
    assert_eq!(
        without_spaces,
        "#![disable_jit]#[repr(u8)]#[derive(Debug)]enumHealth{Low,High}\
         fndefaults(){letplain=#{\"health\":100};#{\"armor\":0,\"tags\":#{}}}"
    );
}

#[test]
fn interpolates_idents_as_raw_text() {
    let name = "HealthComponent";
    let ty = "f32";
    let s = xur_quote! { struct #name { health: mono::Field<#ty> } };
    assert_eq!(
        norm(&s),
        "struct HealthComponent { health : mono :: Field < f32 > }"
    );
}

#[test]
fn str_wrapper_emits_quoted_literal() {
    let asm = Str("RoR2");
    let field = Str("max\"Health");
    let s = xur_quote! { rt.field_offset(#asm, #field) };
    assert_eq!(norm(&s), r#"rt.field_offset ( "RoR2" , "max\"Health" )"#);
}

#[test]
fn prejoined_fragment_goes_in_as_one_var() {
    // The v1 substitute for repetition: pre-join, interpolate once.
    let fields = ["health: 0", "armor: 0"].join(", ");
    let name = "Body";
    let s = xur_quote! { Ok(#name { #fields }) };
    assert_eq!(norm(&s), "Ok ( Body { health: 0, armor: 0 } )");
}

#[test]
fn interpolation_separated_from_adjacent_idents() {
    // `fn`+`#name` must not merge into `fnmain`.
    let name = "main";
    let s = xur_quote! { fn #name() {} };
    assert_eq!(norm(&s), "fn main () {}");
}
