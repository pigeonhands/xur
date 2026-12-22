# xur-macros

[![crates.io](https://img.shields.io/crates/v/xur-macros)](https://crates.io/crates/xur-macros)
[![docs.rs](https://img.shields.io/docsrs/xur-macros)](https://docs.rs/xur-macros)
[![license](https://img.shields.io/crates/l/xur-macros)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

Procedural macros for writing macro expanders for the
[Xur](https://github.com/pigeonhands/xur) language.

`xur_quote!` builds xur source text from xur written inline, with `#name`
interpolation. It calls `ToXur::to_xur` on what it interpolates; expanders
use the trait from `xur_resolve::macros`, which re-exports the macro beside
it. The example declares a small trait of its own to stand alone.

## Usage

```rust
use xur_macros::xur_quote;

trait ToXur {
    fn to_xur(&self, out: &mut String);
}

impl ToXur for &str {
    fn to_xur(&self, out: &mut String) {
        out.push_str(self);
    }
}

let name = "HealthComponent";
let fields = "health: 0, armor: 0";

let source: String = xur_quote! {
    #[derive(Debug)]
    impl #name {
        fn empty() -> #name {
            #name { #fields }
        }
    }
};

let tokens: Vec<&str> = source.split_whitespace().collect();
assert_eq!(
    tokens.join(" "),
    "#[derive(Debug)] impl HealthComponent { fn empty() -> HealthComponent \
     { HealthComponent { health: 0, armor: 0 } } }"
);
```

Part of the [Xur](https://github.com/pigeonhands/xur) workspace;
`xur_resolve::macros` re-exports the macro.
