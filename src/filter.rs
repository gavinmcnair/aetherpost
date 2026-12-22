//! The one-field filter: plain words match anywhere, `word:value` is exact.
//!
//! `source:sent` (made here) or `source:captured` (seen by the proxy)
//! `host:example.com` `method:post` `status:404` (or `status:4xx`) `type:json` `has:error`

use crate::exchange::Exchange;

pub struct Filter {
    terms: Vec<Term>,
}

enum Term {
    Word(String),
    Host(String),
    Method(String),
    Status(String),
    Kind(String),
    Has(String),
    Source(String),
}

impl Filter {
    pub fn parse(text: &str) -> Filter {
        let terms = text
            .split_whitespace()
            .map(|word| {
                let lower = word.to_lowercase();
                match lower.split_once(':') {
                    Some(("host", v)) if !v.is_empty() => Term::Host(v.into()),
                    Some(("method", v)) if !v.is_empty() => Term::Method(v.into()),
                    Some(("status", v)) if !v.is_empty() => Term::Status(v.into()),
                    Some(("type", v)) if !v.is_empty() => Term::Kind(v.into()),
                    Some(("has", v)) if !v.is_empty() => Term::Has(v.into()),
                    Some(("source", v)) if !v.is_empty() => Term::Source(v.into()),
                    _ => Term::Word(lower),
                }
            })
            .collect();
        Filter { terms }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    pub fn matches(&self, e: &Exchange) -> bool {
        self.terms.iter().all(|term| match term {
            Term::Word(w) => {
                e.url().to_lowercase().contains(w)
                    || e.method.to_lowercase() == *w
                    || e.status.is_some_and(|s| s.to_string() == *w)
                    || e.mime().is_some_and(|m| m.to_lowercase().contains(w))
            }
            Term::Host(h) => e.host.to_lowercase() == *h || e.host.to_lowercase().ends_with(&format!(".{h}")),
            Term::Method(m) => e.method.to_lowercase() == *m,
            Term::Status(s) => match e.status {
                Some(code) => {
                    let code = code.to_string();
                    match s.strip_suffix("xx") {
                        Some(prefix) => code.starts_with(prefix),
                        None => code == *s,
                    }
                }
                None => false,
            },
            Term::Kind(k) => e.kind() == Some(k.as_str()) || e.mime().is_some_and(|m| m.to_lowercase() == *k),
            Term::Source(s) => match s.as_str() {
                "sent" => e.sent,
                "captured" => !e.sent,
                _ => false,
            },
            Term::Has(what) => match what.as_str() {
                "error" => e.failed(),
                "body" => !e.request_body.is_empty() || !e.response_body.is_empty(),
                "tunnel" => e.tunnel,
                "response" => e.status.is_some(),
                _ => false,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exchange(method: &str, host: &str, status: u16) -> Exchange {
        Exchange {
            method: method.into(),
            scheme: "http".into(),
            host: host.into(),
            port: 80,
            path: "/api/users".into(),
            status: Some(status),
            response_headers: vec![("Content-Type".into(), "application/json; charset=utf-8".into())],
            ..Default::default()
        }
    }

    #[test]
    fn words_and_fields() {
        let e = exchange("POST", "api.example.com", 404);
        for ok in ["", "users", "post", "404", "host:example.com", "status:4xx", "type:json", "has:error", "json api"] {
            assert!(Filter::parse(ok).matches(&e), "{ok}");
        }
        for no in ["host:ample.com", "status:5xx", "method:get", "type:html", "has:tunnel", "nothing"] {
            assert!(!Filter::parse(no).matches(&e), "{no}");
        }
    }
}
