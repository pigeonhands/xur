//! Document symbols: the outline of a file.

use tower_lsp::lsp_types::*;
use xur_ast::{FieldDef, Item, ItemKind, VariantData};
use xur_bytecode::type_name;
use xur_span::{Ident, Span};

use crate::state::AnalysisState;

/// The items of the document `uri`, with their fields, variants and
/// methods under them.
pub fn document_symbols(state: &AnalysisState, uri: &Url) -> Option<Vec<DocumentSymbol>> {
    let path = crate::util::uri_to_path(uri)?;
    let module = state.program.krate.module(state.program.module_at(&path)?);
    Some(item_symbols(state, &module.ast.items))
}

fn item_symbols(state: &AnalysisState, items: &[Item]) -> Vec<DocumentSymbol> {
    items
        .iter()
        .filter_map(|item| item_symbol(state, item))
        .collect()
}

fn item_symbol(state: &AnalysisState, item: &Item) -> Option<DocumentSymbol> {
    let named = |ident: Ident, kind, children| {
        symbol(
            state,
            ident.to_string(),
            kind,
            item.span,
            ident.span,
            children,
        )
    };
    Some(match &item.kind {
        ItemKind::Use(_) => return None,
        ItemKind::Const(constant) => named(constant.ident, SymbolKind::CONSTANT, Vec::new()),
        ItemKind::Fn(function) => named(function.ident, SymbolKind::FUNCTION, Vec::new()),
        ItemKind::Struct(ident, _, data) => {
            named(*ident, SymbolKind::STRUCT, field_symbols(state, data))
        }
        ItemKind::Enum(ident, _, definition) => {
            let variants = definition.variants.iter().map(|variant| {
                symbol(
                    state,
                    variant.ident.to_string(),
                    SymbolKind::ENUM_MEMBER,
                    variant.span,
                    variant.ident.span,
                    field_symbols(state, &variant.data),
                )
            });
            named(*ident, SymbolKind::ENUM, variants.collect())
        }
        ItemKind::Impl(implementation) => {
            let ty = &implementation.self_ty;
            let name = format!("impl {}", type_name(state.program.resolutions(), ty));
            let methods = item_symbols(state, &implementation.items);
            symbol(state, name, SymbolKind::OBJECT, item.span, ty.span, methods)
        }
    })
}

/// The named fields of a struct or variant.
fn field_symbols(state: &AnalysisState, data: &VariantData) -> Vec<DocumentSymbol> {
    let fields: &[FieldDef] = match data {
        VariantData::Struct(fields) => fields,
        VariantData::Tuple(_) | VariantData::Unit => &[],
    };
    let named = fields
        .iter()
        .filter_map(|field| Some((field, field.ident?)));
    named
        .map(|(field, ident)| {
            let (name, kind) = (ident.to_string(), SymbolKind::FIELD);
            symbol(state, name, kind, field.span, ident.span, Vec::new())
        })
        .collect()
}

fn symbol(
    state: &AnalysisState,
    name: String,
    kind: SymbolKind,
    span: Span,
    name_span: Span,
    children: Vec<DocumentSymbol>,
) -> DocumentSymbol {
    #[allow(deprecated)] // `deprecated` has to be given a value.
    DocumentSymbol {
        name,
        detail: None,
        kind,
        tags: None,
        deprecated: None,
        range: state.range(span),
        selection_range: state.range(name_span),
        children: (!children.is_empty()).then_some(children),
    }
}
