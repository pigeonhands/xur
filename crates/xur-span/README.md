# xur-span

[![crates.io](https://img.shields.io/crates/v/xur-span)](https://crates.io/crates/xur-span)
[![docs.rs](https://img.shields.io/docsrs/xur-span)](https://docs.rs/xur-span)
[![license](https://img.shields.io/crates/l/xur-span)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

Source positions and interned names for the
[Xur](https://github.com/pigeonhands/xur) language.

Every file of a program is laid out in one space of byte positions, so a
`Span` says which file it is in as well as where. Lines and columns are
worked out when something asks for them. A `FileLoader` is where files come
from: the disk, memory, or unsaved editor buffers over the disk.

## Usage

```rust
use xur_span::{LineCol, SourceMap, Span, Symbol};

let mut source_map = SourceMap::new();
let first = source_map.add_file("first.xur", "fn main() {}");
let second = source_map.add_file("second.xur", "let total = 1;\nlet α = total;");

// A position belongs to one file, whichever it is.
let position = second.start + 19;
let file = source_map.lookup_file(position);
assert_eq!(file.name, "second.xur");
assert_eq!(file.line_col(position), LineCol { line: 2, col: 5 });
assert_eq!(file.offset_of(LineCol { line: 2, col: 5 }), Some(position));
assert_eq!(source_map.slice(Span::new(position, position + 2)), "α");
assert!(source_map.try_lookup_file(first.start).is_some());

// Names are interned: equal text is the same small, copyable symbol.
assert_eq!(Symbol::intern("total"), Symbol::intern("total"));
assert_eq!(Symbol::intern("total").as_str(), "total");
```

Part of the [Xur](https://github.com/pigeonhands/xur) workspace; the `xur`
crate re-exports it.
