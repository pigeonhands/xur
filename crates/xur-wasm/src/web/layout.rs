//! Layout helpers: rows, columns, grids, cards, headings, lists and tables.

use xur::runtime::registry::{ModuleBuilder, RawSig};
use xur::runtime::{Context, RunResult, RuntimeError, TypeDesc, Value};

use super::data::pairs;
use super::{escape, html_of, list_arg, node, node_type, text_of};

pub fn register(module: &mut ModuleBuilder<'_>) {
    module
        .raw_function_sig("row", RawSig::new().param("children", TypeDesc::list(TypeDesc::ANY)).optional("gap", TypeDesc::INT).returns(node_type()), |cx, args| {
            flex(cx, args, "xw-row", "web::row")
        })
        .raw_function_sig("col", RawSig::new().param("children", TypeDesc::list(TypeDesc::ANY)).optional("gap", TypeDesc::INT).returns(node_type()), |cx, args| {
            flex(cx, args, "xw-col", "web::col")
        })
        .raw_function_sig("grid", RawSig::new().param("columns", TypeDesc::INT).param("children", TypeDesc::list(TypeDesc::ANY)).returns(node_type()), |cx, args| {
            let [Value::Int(columns), children] = args else {
                return Err(RuntimeError::new(
                    "`web::grid` takes a column count and a list",
                ));
            };
            let columns = columns.to_i64().unwrap_or(1).clamp(1, 24);
            let children = items(cx, children, "web::grid", "xw-cell")?;
            node(
                cx,
                format!(
                    "<div class=\"xw-grid\" style=\"grid-template-columns:repeat({columns},minmax(0,1fr))\">{children}</div>"
                ),
            )
        })
        .raw_function_sig("card", RawSig::new().param("title", TypeDesc::ANY).param("body", TypeDesc::ANY).returns(node_type()), |cx, args| {
            let [title, body] = args else {
                return Err(RuntimeError::new("`web::card` takes a title and a body"));
            };
            let title = escape(&text_of(cx, title));
            let body = html_of(cx, body)?;
            node(
                cx,
                format!(
                    "<section class=\"xw-card\"><header class=\"xw-card-title\">{title}</header><div class=\"xw-card-body\">{body}</div></section>"
                ),
            )
        })
        .raw_function_sig("heading", RawSig::new().param("level", TypeDesc::INT).param("text", TypeDesc::ANY).returns(node_type()), |cx, args| {
            let [Value::Int(level), text] = args else {
                return Err(RuntimeError::new("`web::heading` takes a level and text"));
            };
            let level = level.to_i64().unwrap_or(1).clamp(1, 6);
            let text = escape(&text_of(cx, text));
            node(cx, format!("<h{level} class=\"xw-h\">{text}</h{level}>"))
        })
        .raw_function_sig("code", RawSig::new().param("text", TypeDesc::ANY).returns(node_type()), |cx, args| {
            let [text] = args else {
                return Err(RuntimeError::new("`web::code` takes text"));
            };
            let text = escape(&text_of(cx, text));
            node(cx, format!("<pre class=\"xw-code\">{text}</pre>"))
        })
        .raw_function_sig("list", RawSig::new().param("items", TypeDesc::list(TypeDesc::ANY)).returns(node_type()), |cx, args| {
            let [list] = args else {
                return Err(RuntimeError::new("`web::list` takes a list"));
            };
            let items = items(cx, list, "web::list", "")?;
            node(cx, format!("<ul class=\"xw-list\">{items}</ul>"))
        })
        .raw_function_sig("table", RawSig::new().param("headers", TypeDesc::list(TypeDesc::ANY)).param("rows", TypeDesc::list(TypeDesc::list(TypeDesc::ANY))).returns(node_type()), |cx, args| {
            let [headers, rows] = args else {
                return Err(RuntimeError::new(
                    "`web::table` takes a list of headers and a list of rows",
                ));
            };
            let mut html = String::from("<table class=\"xw-table\"><thead><tr>");
            for header in list_arg(headers, "`web::table`")? {
                html.push_str(&format!("<th>{}</th>", html_of(cx, &header)?));
            }
            html.push_str("</tr></thead><tbody>");
            for row in list_arg(rows, "`web::table`")? {
                html.push_str("<tr>");
                for cell in list_arg(&row, "each row of `web::table`")? {
                    html.push_str(&format!("<td>{}</td>", html_of(cx, &cell)?));
                }
                html.push_str("</tr>");
            }
            html.push_str("</tbody></table>");
            node(cx, html)
        })
        .raw_function_sig("table_values", RawSig::new().param("rows", TypeDesc::list(TypeDesc::ANY)).returns(node_type()), |cx, args| {
            let [rows] = args else {
                return Err(RuntimeError::new(
                    "`web::table_values` takes a list of structs, records or maps",
                ));
            };
            // Columns are the fields of the rows, in the order they first
            // appear; a row without one leaves its cell empty.
            let mut columns: Vec<String> = Vec::new();
            let mut table: Vec<Vec<(String, Value)>> = Vec::new();
            for row in list_arg(rows, "`web::table_values`")? {
                let fields = pairs(cx, &row).map_err(|_| {
                    RuntimeError::new(
                        "each row of `web::table_values` must be a struct, record or map",
                    )
                })?;
                for (name, _) in &fields {
                    if !columns.contains(name) {
                        columns.push(name.clone());
                    }
                }
                table.push(fields);
            }
            let mut html = String::from("<table class=\"xw-table\"><thead><tr>");
            for column in &columns {
                html.push_str(&format!("<th>{}</th>", escape(column)));
            }
            html.push_str("</tr></thead><tbody>");
            for row in table {
                html.push_str("<tr>");
                for column in &columns {
                    let cell = match row.iter().find(|(name, _)| name == column) {
                        Some((_, value)) => html_of(cx, value)?,
                        None => String::new(),
                    };
                    html.push_str(&format!("<td>{cell}</td>"));
                }
                html.push_str("</tr>");
            }
            html.push_str("</tbody></table>");
            node(cx, html)
        });
}

/// `row(children, gap?)` / `col(children, gap?)`.
fn flex(cx: &mut dyn Context, args: &[Value], class: &str, name: &str) -> RunResult<Value> {
    let (children, gap) = match args {
        [children] => (children, None),
        [children, Value::Int(gap)] => (children, gap.to_i64()),
        _ => {
            return Err(RuntimeError::new(format!(
                "`{name}` takes a list and an optional gap in pixels"
            )));
        }
    };
    let style = gap
        .map(|gap| format!(" style=\"gap:{}px\"", gap.clamp(0, 512)))
        .unwrap_or_default();
    let children = items(cx, children, name, "")?;
    node(
        cx,
        format!("<div class=\"{class}\"{style}>{children}</div>"),
    )
}

/// Each item of `list` as HTML, wrapped in `<li>` (when `class` is empty
/// and the parent is a list) or a `<div class>`, or as-is for flex parents.
fn items(cx: &mut dyn Context, list: &Value, name: &str, class: &str) -> RunResult<String> {
    let mut html = String::new();
    for item in list_arg(list, &format!("`{name}`"))? {
        let inner = html_of(cx, &item)?;
        match (name, class) {
            ("web::list", _) => html.push_str(&format!("<li>{inner}</li>")),
            (_, "") => html.push_str(&format!("<div>{inner}</div>")),
            (_, class) => html.push_str(&format!("<div class=\"{class}\">{inner}</div>")),
        }
    }
    Ok(html)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{shown, shown_with};

    #[test]
    fn rows_and_cards_nest() {
        assert_eq!(
            shown(r#"web::show(web::row([web::card("<T>", "a"), 1], 8));"#),
            "<div class=\"xw-row\" style=\"gap:8px\">\
             <div><section class=\"xw-card\"><header class=\"xw-card-title\">&lt;T&gt;</header>\
             <div class=\"xw-card-body\">a</div></section></div><div>1</div></div>"
        );
    }

    #[test]
    fn table_values_takes_structs_records_and_maps() {
        assert_eq!(
            shown_with(
                "struct P { name: str, age: u8 }",
                r#"web::show(web::table_values([P { name: "<a>", age: 3 }, #{"name": "b", "extra": 1}]));"#
            ),
            "<table class=\"xw-table\"><thead><tr><th>name</th><th>age</th><th>extra</th></tr></thead>\
             <tbody><tr><td>&lt;a&gt;</td><td>3</td><td></td></tr><tr><td>b</td><td></td><td>1</td></tr>\
             </tbody></table>"
        );
    }

    #[test]
    fn tables_escape_cells() {
        assert_eq!(
            shown(
                r#"web::show(web::table(["k", "v"], [["a", "<b>"], ["c", web::raw("<i>d</i>")]]));"#
            ),
            "<table class=\"xw-table\"><thead><tr><th>k</th><th>v</th></tr></thead><tbody>\
             <tr><td>a</td><td>&lt;b&gt;</td></tr><tr><td>c</td><td><i>d</i></td></tr></tbody></table>"
        );
    }

    #[test]
    fn grid_headings_code_and_lists() {
        assert_eq!(
            shown(
                r#"web::show(web::grid(2, ["a"]), web::heading(9, "h"), web::code("x<y"), web::list([1, 2]));"#
            ),
            "<div class=\"xw-grid\" style=\"grid-template-columns:repeat(2,minmax(0,1fr))\"><div class=\"xw-cell\">a</div></div>\
             <h6 class=\"xw-h\">h</h6><pre class=\"xw-code\">x&lt;y</pre>\
             <ul class=\"xw-list\"><li>1</li><li>2</li></ul>"
        );
    }
}
