use std::sync::Arc;

use facet::Facet;
use xur_runtime::{Opt, Registry, XurStr};

/// A regex error. The pattern failed to compile; the message says why.
/// Match it as `Err(regex::Error::Invalid(msg))`.
#[derive(Clone, Facet)]
#[repr(C)]
pub enum Error {
    Invalid(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Invalid(m) => write!(f, "invalid regex: {m}"),
        }
    }
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::regex", |module| {
        module.ty::<Error>("Error");
        module.named_function("new", &["pattern"], |pattern: XurStr| {
            regex::Regex::new(&pattern)
                .map(|re| Regex(Arc::new(re)))
                .map_err(|e| Error::Invalid(e.to_string()))
        });

        module
            .ty::<Regex>("Regex")
            .named_method("is_match", &["text"], |re: &Regex, text: XurStr| {
                re.0.is_match(&text)
            })
            .named_method("find", &["text"], |re: &Regex, text: XurStr| {
                re.0.find(&text).map(|m| m.as_str().to_string())
            })
            .named_method("find_all", &["text"], |re: &Regex, text: XurStr| {
                re.0.find_iter(&text)
                    .map(|m| m.as_str().to_string())
                    .collect::<Vec<_>>()
            })
            .named_method(
                "captures",
                &["text"],
                |re: &Regex, text: XurStr| -> Opt<Vec<Option<String>>> {
                    Opt(re.0.captures(&text).map(|caps| {
                        caps.iter()
                            .map(|m| m.map(|m| m.as_str().to_string()))
                            .collect::<Vec<Option<String>>>()
                    }))
                },
            )
            .named_method(
                "replace",
                &["text", "replacement"],
                |re: &Regex, text: XurStr, replacement: XurStr| {
                    re.0.replace(&text, &*replacement).into_owned()
                },
            )
            .named_method(
                "replace_all",
                &["text", "replacement"],
                |re: &Regex, text: XurStr, replacement: XurStr| {
                    re.0.replace_all(&text, &*replacement).into_owned()
                },
            )
            .named_method("split", &["text"], |re: &Regex, text: XurStr| {
                re.0.split(&text).map(|s| s.to_string()).collect::<Vec<_>>()
            });
    });
}

#[derive(Clone, Facet)]
#[facet(opaque)]
struct Regex(Arc<regex::Regex>);

impl std::fmt::Display for Regex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "/{}/", self.0.as_str())
    }
}
