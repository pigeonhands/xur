//! Patterns: the types of the values they match, and of what they bind.

use xur_ast::{Pat, PatKind, Path, VariantData};
use xur_resolve::{DefId, DefKind, Res};

use super::FnCtxt;
use crate::ty::Ty;

impl FnCtxt<'_, '_> {
    /// Checks that `pat` matches values of type `expected`, giving the
    /// variables it binds their types.
    pub fn check_pat(&mut self, pat: &Pat, expected: &Ty) {
        self.record_pat(pat.id, expected);
        match &pat.kind {
            PatKind::Wild | PatKind::Err => {}
            PatKind::Ident(_) => match self.env.resolutions.res.get(&pat.id).copied() {
                Some(Res::Local(id)) if id == pat.id => {
                    self.locals.insert(pat.id, expected.clone());
                }
                Some(res) => self.check_path_pat(res, expected, pat),
                None => {}
            },
            PatKind::Lit(lit) => {
                let ty = self.lit_ty(&lit.kind);
                self.coerce(pat.span, expected, &ty);
            }
            PatKind::Path(path) => {
                if let Some(&res) = self.env.resolutions.res.get(&path.id) {
                    self.check_path_pat(res, expected, pat);
                }
            }
            PatKind::TupleStruct(path, pats) => {
                let fields = self.ctor_fields(path, expected, pat);
                for (i, sub) in pats.iter().enumerate() {
                    let ty = fields
                        .as_ref()
                        .and_then(|f| f.get(i).map(|(_, ty)| ty.clone()))
                        .unwrap_or(Ty::Unknown);
                    self.check_pat(sub, &ty);
                }
            }
            PatKind::Struct { path, fields, .. } => {
                let ctor_fields = self.ctor_fields(path, expected, pat);
                for field in fields {
                    let ty = ctor_fields
                        .as_ref()
                        .and_then(|f| {
                            f.iter().find(|(name, _)| {
                                name.as_deref() == Some(field.ident.name.as_str())
                            })
                        })
                        .map_or(Ty::Unknown, |(_, ty)| ty.clone());
                    self.check_pat(&field.pat, &ty);
                }
            }
            PatKind::Tuple(pats) if pats.is_empty() => self.coerce(pat.span, expected, &Ty::Unit),
            PatKind::Tuple(pats) => {
                let elems = match self.table.shallow(expected) {
                    Ty::Tuple(elems) if elems.len() == pats.len() => elems,
                    _ => {
                        let elems: Vec<_> = pats.iter().map(|_| self.table.fresh()).collect();
                        self.coerce(pat.span, expected, &Ty::Tuple(elems.clone()));
                        elems
                    }
                };
                for (sub, ty) in pats.iter().zip(&elems) {
                    self.check_pat(sub, ty);
                }
            }
            PatKind::List(pats, _) => {
                let elem = match self.table.shallow(expected) {
                    Ty::List(elem) => *elem,
                    _ => {
                        let elem = self.table.fresh();
                        self.coerce(pat.span, expected, &Ty::list(elem.clone()));
                        elem
                    }
                };
                for sub in pats {
                    self.check_pat(sub, &elem);
                }
            }
            PatKind::Paren(inner) => self.check_pat(inner, expected),
        }
    }

    /// A unit variant, unit struct or constant used as a pattern.
    fn check_path_pat(&mut self, res: Res, expected: &Ty, pat: &Pat) {
        let ty = match res {
            Res::Def(DefKind::Variant | DefKind::Struct, def) => match self.env.adt_of(def) {
                Some(adt) => self.fresh_adt(adt).0,
                None => return,
            },
            Res::Def(DefKind::NativeVariant(id), _) => Ty::Native(id),
            Res::Def(DefKind::Const, def) => {
                let ty = self.env.const_ty(def);
                self.table.freshen(&ty)
            }
            _ => return,
        };
        self.coerce(pat.span, expected, &ty);
    }

    /// The fields of the struct or variant `path` names, by name (`None`
    /// for positional ones) with their types, once the type it builds is
    /// unified with `expected`.
    fn ctor_fields(
        &mut self,
        path: &Path,
        expected: &Ty,
        pat: &Pat,
    ) -> Option<Vec<(Option<String>, Ty)>> {
        let res = self.env.resolutions.res.get(&path.id).copied()?;
        let def: DefId = match res {
            Res::Def(DefKind::Variant | DefKind::Struct, def) => def,
            Res::Def(DefKind::NativeVariant(id), _) => {
                self.coerce(pat.span, expected, &Ty::Native(id));
                return None;
            }
            _ => return None,
        };
        let adt = self.env.adt_of(def)?;
        let (ty, subst) = self.fresh_adt(adt);
        self.coerce(pat.span, expected, &ty);
        let fields = match self.env.items.get(def)? {
            xur_resolve::ItemRef::Ctor {
                data: VariantData::Struct(fields) | VariantData::Tuple(fields),
                ..
            } => fields,
            _ => return Some(Vec::new()),
        };
        Some(
            fields
                .iter()
                .map(|f| {
                    let ty = self.env.lower_ty(&f.ty, None).subst(&subst);
                    (f.ident.map(|i| i.name.to_string()), self.table.freshen(&ty))
                })
                .collect(),
        )
    }
}
