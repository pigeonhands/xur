//! Helpers for looking at data: hex dumps, key/value tables and download
//! links for files a script wrote.

use xur::runtime::convert::native_object_to_record;
use xur::runtime::registry::{ModuleBuilder, RawSig};
use xur::runtime::{Context, RunResult, RuntimeError, TypeDesc, Value, lock};

use super::{escape, html_of, list_arg, node, node_type, text_of};
use crate::vfs::normalize;

/// Past this many bytes, `hexdump` stops and says how many it left out.
const HEXDUMP_LIMIT: usize = 64 * 1024;

pub fn register(module: &mut ModuleBuilder<'_>) {
    module
        .raw_function_sig("hexdump", RawSig::new().param("data", TypeDesc::BYTES).optional("offset", TypeDesc::union([TypeDesc::INT, TypeDesc::PTR])).optional("len", TypeDesc::INT).returns(node_type()), |cx, args| {
            let usage = || {
                RuntimeError::new(
                    "`web::hexdump` takes bytes, then optionally the offset to label the first \
                     byte with and how many bytes to show",
                )
            };
            let (data, rest) = args.split_first().ok_or_else(usage)?;
            let base = match rest.first() {
                None => 0,
                Some(Value::Int(offset)) => offset.to_i64().unwrap_or(0).max(0) as u64,
                Some(Value::Ptr(pointer)) => pointer.address,
                Some(_) => return Err(usage()),
            };
            let limit = match rest.get(1) {
                None => HEXDUMP_LIMIT,
                Some(Value::Int(len)) => len.to_usize().unwrap_or(0).min(HEXDUMP_LIMIT),
                Some(_) => return Err(usage()),
            };
            if rest.len() > 2 {
                return Err(usage());
            }
            let bytes = bytes_arg(data)?;
            node(cx, hexdump(&bytes, base, limit))
        })
        .raw_function_sig("kv", RawSig::new().param("value", TypeDesc::ANY).returns(node_type()), |cx, args| {
            let [value] = args else {
                return Err(RuntimeError::new(
                    "`web::kv` takes a map, a struct or a list of pairs",
                ));
            };
            let mut html = String::from("<table class=\"xw-kv\"><tbody>");
            for (key, value) in pairs(cx, value)? {
                html.push_str(&format!(
                    "<tr><th>{}</th><td>{}</td></tr>",
                    escape(&key),
                    html_of(cx, &value)?
                ));
            }
            html.push_str("</tbody></table>");
            node(cx, html)
        })
        .raw_function_sig("download", RawSig::new().param("path", TypeDesc::STR).optional("label", TypeDesc::ANY).returns(node_type()), |cx, args| {
            let (path, label) = match args {
                [Value::Str(path)] => (path.to_string(), None),
                [Value::Str(path), label] => (path.to_string(), Some(text_of(cx, label))),
                _ => {
                    return Err(RuntimeError::new(
                        "`web::download` takes a file path and an optional label",
                    ));
                }
            };
            let path = normalize(&path);
            let label = label.unwrap_or_else(|| path.rsplit('/').next().unwrap_or("").to_owned());
            node(
                cx,
                format!(
                    "<a class=\"xw-download\" href=\"#\" data-path=\"{}\">{}</a>",
                    escape(&path),
                    escape(&label)
                ),
            )
        })
        // A link that, clicked, calls this script's `function` with `value`
        // (sent as JSON): a widget's output can act on what it found.
        .raw_function_sig("action", RawSig::new().param("label", TypeDesc::ANY).param("function", TypeDesc::STR).optional("value", TypeDesc::ANY).returns(node_type()), |cx, args| {
            let (label, function, value) = match args {
                [label, Value::Str(function)] => (label, function.to_string(), None),
                [label, Value::Str(function), value] => (label, function.to_string(), Some(value)),
                _ => {
                    return Err(RuntimeError::new(
                        "`web::action` takes a label, a function name and an optional value",
                    ));
                }
            };
            let json = match value {
                Some(value) => xur::std::json::to_json(cx, value).map_err(|error| {
                    RuntimeError::new(format!(
                        "`web::action`: can't send this value: {}",
                        error.message()
                    ))
                })?,
                None => serde_json::Value::Null,
            };
            let label = html_of(cx, label)?;
            node(
                cx,
                format!(
                    "<a class=\"xw-action\" href=\"#\" data-function=\"{}\" data-value=\"{}\">{}</a>",
                    escape(&function),
                    escape(&json.to_string()),
                    label
                ),
            )
        });
}

fn bytes_arg(value: &Value) -> RunResult<Vec<u8>> {
    match value {
        Value::Bytes(bytes) => Ok(lock(bytes).clone()),
        Value::Str(s) => Ok(s.as_bytes().to_vec()),
        Value::List(_) => list_arg(value, "`web::hexdump`")?
            .iter()
            .map(|v| match v {
                Value::Int(n) => n
                    .to_i64()
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or_else(|| RuntimeError::new("`web::hexdump`: list items must be bytes")),
                _ => Err(RuntimeError::new(
                    "`web::hexdump`: list items must be bytes",
                )),
            })
            .collect(),
        _ => Err(RuntimeError::new("`web::hexdump` takes bytes")),
    }
}

/// 16 bytes per line: offset, hex (split in two groups of 8) and ASCII,
/// for the first `limit` bytes.
fn hexdump(bytes: &[u8], base: u64, limit: usize) -> String {
    let shown = &bytes[..bytes.len().min(limit)];
    let mut html = String::from("<pre class=\"xw-hex\">");
    for (i, line) in shown.chunks(16).enumerate() {
        let offset = base.wrapping_add((i * 16) as u64);
        let mut hex = String::new();
        for j in 0..16 {
            if j == 8 {
                hex.push(' ');
            }
            match line.get(j) {
                Some(b) => hex.push_str(&format!("{b:02x} ")),
                None => hex.push_str("   "),
            }
        }
        let ascii: String = line
            .iter()
            .map(|&b| {
                if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        html.push_str(&format!(
            "<span class=\"xw-off\">{offset:08x}</span>  <span class=\"xw-bytes\">{}</span> <span class=\"xw-ascii\">{}</span>\n",
            hex.trim_end(),
            escape(&ascii)
        ));
    }
    if bytes.len() > shown.len() {
        html.push_str(&format!(
            "<span class=\"xw-more\">… {} more bytes</span>\n",
            bytes.len() - shown.len()
        ));
    }
    html.push_str("</pre>");
    html
}

/// The entries of a map (sorted by key), the fields of a struct (a script's or
/// a native one, such as a parsed file's header), or a list of `(key, value)`
/// pairs, with keys as text.
pub(super) fn pairs(cx: &mut dyn Context, value: &Value) -> RunResult<Vec<(String, Value)>> {
    match value {
        Value::Map(map) => {
            let mut entries: Vec<(String, Value)> = map
                .iter()
                .map(|entry| (entry.key().value().clone(), entry.value().clone()))
                .collect::<Vec<_>>()
                .into_iter()
                .map(|(k, v)| (text_of(cx, &k), v))
                .collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Ok(entries)
        }
        Value::Record(record) => Ok(record
            .fields
            .iter()
            .map(|(name, value)| (name.as_str().to_owned(), value.clone()))
            .collect()),
        Value::Native(object) => {
            let record = native_object_to_record(cx, object)?.ok_or_else(|| {
                RuntimeError::new(format!(
                    "`web::kv`: {} has no fields to show",
                    cx.describe_type(value)
                ))
            })?;
            pairs(cx, &Value::record(record))
        }
        Value::Adt(adt) => {
            let info = cx
                .adt_info(adt.ctor)
                .ok_or_else(|| RuntimeError::new("`web::kv`: unknown struct"))?;
            Ok(info
                .fields
                .iter()
                .zip(&adt.fields)
                .enumerate()
                .map(|(i, (field, value))| {
                    let name = field
                        .name
                        .map_or_else(|| i.to_string(), |n| n.as_str().to_owned());
                    (name, value.clone())
                })
                .collect())
        }
        Value::List(_) | Value::Tuple(_) => list_arg(value, "`web::kv`")?
            .iter()
            .map(|pair| match list_arg(pair, "`web::kv`")?.as_slice() {
                [k, v] => Ok((text_of(cx, k), v.clone())),
                _ => Err(RuntimeError::new(
                    "`web::kv`: each item of a list must be a (key, value) pair",
                )),
            })
            .collect(),
        _ => Err(RuntimeError::new(
            "`web::kv` takes a map, a struct or a list of pairs",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::shown;
    use super::{HEXDUMP_LIMIT, hexdump};

    #[test]
    fn hexdump_lines() {
        let html = hexdump(b"MZ\x90\x00<tag>0123456789", 0x400, HEXDUMP_LIMIT);
        assert_eq!(
            html,
            "<pre class=\"xw-hex\">\
             <span class=\"xw-off\">00000400</span>  <span class=\"xw-bytes\">4d 5a 90 00 3c 74 61 67  3e 30 31 32 33 34 35 36</span> <span class=\"xw-ascii\">MZ..&lt;tag&gt;0123456</span>\n\
             <span class=\"xw-off\">00000410</span>  <span class=\"xw-bytes\">37 38 39</span> <span class=\"xw-ascii\">789</span>\n\
             </pre>"
        );
    }

    #[test]
    fn hexdump_truncates() {
        let html = hexdump(&vec![0; 70_000], 0, HEXDUMP_LIMIT);
        assert!(html.contains("… 4464 more bytes"));
    }

    #[test]
    fn hexdump_limits_and_labels() {
        let html = shown(r#"web::show(web::hexdump(b"abcdefghijklmnopqrstuvwxyz", 0x10, 4));"#);
        assert!(html.contains("00000010"), "{html}");
        assert!(html.contains(">abcd<"), "{html}");
        assert!(html.contains("… 22 more bytes"), "{html}");
    }

    #[test]
    fn kv_from_maps_structs_and_pairs() {
        assert_eq!(
            shown(r#"web::show(web::kv(#{"b": 2, "a": "<1>"}));"#),
            "<table class=\"xw-kv\"><tbody><tr><th>a</th><td>&lt;1&gt;</td></tr><tr><th>b</th><td>2</td></tr></tbody></table>"
        );
        let html = shown(r#"web::show(web::kv([("k", 3)]));"#);
        assert!(html.contains("<th>k</th><td>3</td>"), "{html}");
        // A native struct's fields, and what has none.
        let html = shown(
            "let dll = std::re::pe::ImageDef::new_dll(std::re::pe::ImageFileMachine::Amd64).write().unwrap();
             let pe = std::re::pe::PEFile::parse(dll).unwrap();
             web::show(web::kv(pe.coff_header));",
        );
        assert!(
            html.contains("<th>machine</th><td>ImageFileMachine::Amd64</td>"),
            "{html}"
        );
    }

    #[test]
    fn download_links() {
        assert_eq!(
            shown(r#"web::show(web::download("out/a b.bin"), web::download("/x", "get"));"#),
            "<a class=\"xw-download\" href=\"#\" data-path=\"/out/a b.bin\">a b.bin</a>\
             <a class=\"xw-download\" href=\"#\" data-path=\"/x\">get</a>"
        );
    }

    #[test]
    fn action_links_carry_the_function_and_value() {
        assert_eq!(
            shown(r#"web::show(web::action("go", "show", #{"offset": 32}));"#),
            "<a class=\"xw-action\" href=\"#\" data-function=\"show\" \
             data-value=\"{&quot;offset&quot;:32}\">go</a>"
        );
    }
}
