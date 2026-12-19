//! Pure routing primitives: path pattern parsing, matching, and request
//! resolution. No plugin/host state lives here so it can be unit tested
//! without a Levitas engine.

use percent_encoding::percent_decode_str;
use std::cmp::Ordering;

/// One parsed segment of a route pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Static(String),
    Param(String),
    Wildcard(String),
}

/// A normalized route pattern.
///
/// Canonical syntax in `raw` always uses `:name` for parameters and
/// `*name` for the trailing wildcard. Both `:name` / `{name}` and
/// `*name` / `{*name}` are accepted in user input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutePattern {
    pub raw: String,
    pub segments: Vec<Segment>,
}

fn is_valid_param_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn push_param(
    segments: &mut Vec<Segment>,
    params: &mut Vec<String>,
    name: &str,
    wildcard: bool,
    is_last: bool,
    pattern: &str,
) -> Result<(), String> {
    if !is_valid_param_name(name) {
        return Err(format!(
            "invalid route parameter name '{}' in pattern '{}'",
            name, pattern
        ));
    }
    if wildcard && !is_last {
        return Err(format!(
            "wildcard segment '*{}' must be the last segment in pattern '{}'",
            name, pattern
        ));
    }
    if params.iter().any(|existing| existing == name) {
        return Err(format!(
            "duplicate route parameter '{}' in pattern '{}'",
            name, pattern
        ));
    }
    params.push(name.to_string());
    if wildcard {
        segments.push(Segment::Wildcard(name.to_string()));
    } else {
        segments.push(Segment::Param(name.to_string()));
    }
    Ok(())
}

/// Parse and canonicalize a route pattern.
///
/// Supported syntax:
/// - `/users/:id` or `/users/{id}` — named parameter capturing one segment.
/// - `/files/*path` or `/files/{*path}` — trailing wildcard capturing the
///   remaining path (possibly empty) joined with `/`.
///
/// Empty segments are collapsed, so `/users/` canonicalizes to `/users`.
pub fn parse_pattern(pattern: &str) -> Result<RoutePattern, String> {
    if !pattern.starts_with('/') {
        return Err(format!("route pattern must start with '/': '{}'", pattern));
    }
    if pattern.contains('?') || pattern.contains('#') {
        return Err(format!(
            "route pattern cannot contain '?' or '#': '{}'",
            pattern
        ));
    }
    let parts: Vec<&str> = pattern.split('/').filter(|part| !part.is_empty()).collect();
    let mut segments = Vec::with_capacity(parts.len());
    let mut params: Vec<String> = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        let is_last = index + 1 == parts.len();
        if let Some(name) = part.strip_prefix(':') {
            push_param(&mut segments, &mut params, name, false, is_last, pattern)?;
        } else if part.len() >= 2 && part.starts_with('{') && part.ends_with('}') {
            let inner = &part[1..part.len() - 1];
            if let Some(name) = inner.strip_prefix('*') {
                push_param(&mut segments, &mut params, name, true, is_last, pattern)?;
            } else {
                push_param(&mut segments, &mut params, inner, false, is_last, pattern)?;
            }
        } else if let Some(name) = part.strip_prefix('*') {
            push_param(&mut segments, &mut params, name, true, is_last, pattern)?;
        } else {
            if part.contains('*') || part.contains('{') || part.contains('}') {
                return Err(format!(
                    "invalid route segment '{}' in pattern '{}'",
                    part, pattern
                ));
            }
            segments.push(Segment::Static((*part).to_string()));
        }
    }
    let raw = if segments.is_empty() {
        "/".to_string()
    } else {
        let rendered: Vec<String> = segments
            .iter()
            .map(|segment| match segment {
                Segment::Static(text) => text.clone(),
                Segment::Param(name) => format!(":{}", name),
                Segment::Wildcard(name) => format!("*{}", name),
            })
            .collect();
        format!("/{}", rendered.join("/"))
    };
    Ok(RoutePattern { raw, segments })
}

impl RoutePattern {
    /// Match decoded request path segments against this pattern, returning
    /// captured parameters in declaration order.
    pub fn match_segments(&self, path: &[String]) -> Option<Vec<(String, String)>> {
        let trailing_wildcard = matches!(self.segments.last(), Some(Segment::Wildcard(_)));
        if trailing_wildcard {
            let prefix_len = self.segments.len() - 1;
            if path.len() < prefix_len {
                return None;
            }
            let mut params = Vec::new();
            for (segment, request_segment) in self.segments[..prefix_len].iter().zip(path.iter()) {
                match segment {
                    Segment::Static(text) => {
                        if text != request_segment {
                            return None;
                        }
                    }
                    Segment::Param(name) => {
                        params.push((name.clone(), request_segment.clone()));
                    }
                    Segment::Wildcard(_) => unreachable!("wildcards are only allowed last"),
                }
            }
            if let Some(Segment::Wildcard(name)) = self.segments.last() {
                params.push((name.clone(), path[prefix_len..].join("/")));
            }
            Some(params)
        } else {
            if path.len() != self.segments.len() {
                return None;
            }
            let mut params = Vec::new();
            for (segment, request_segment) in self.segments.iter().zip(path.iter()) {
                match segment {
                    Segment::Static(text) => {
                        if text != request_segment {
                            return None;
                        }
                    }
                    Segment::Param(name) => {
                        params.push((name.clone(), request_segment.clone()));
                    }
                    Segment::Wildcard(_) => unreachable!("wildcards are only allowed last"),
                }
            }
            Some(params)
        }
    }
}

fn rank_at(pattern: &RoutePattern, index: usize) -> u8 {
    match pattern.segments.get(index) {
        Some(Segment::Static(_)) => 3,
        Some(Segment::Param(_)) => 2,
        Some(Segment::Wildcard(_)) => 1,
        // An exact endpoint outranks a trailing wildcard that also matches
        // with an empty remainder.
        None => 4,
    }
}

/// Compare pattern specificity. `Greater` means `a` is more specific
/// (static > parameter > wildcard; exact endpoint > trailing wildcard).
pub fn compare_specificity(a: &RoutePattern, b: &RoutePattern) -> Ordering {
    let max_len = a.segments.len().max(b.segments.len());
    for index in 0..max_len {
        match rank_at(a, index).cmp(&rank_at(b, index)) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    Ordering::Equal
}

/// Decode a raw URI path into normalized, percent-decoded segments.
pub fn decode_request_segments(raw_path: &str) -> Vec<String> {
    raw_path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(|segment| percent_decode_str(segment).decode_utf8_lossy().into_owned())
        .collect()
}

/// Rebuild a normalized decoded path string from segments.
pub fn normalize_request_path(segments: &[String]) -> String {
    if segments.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", segments.join("/"))
    }
}

/// Routing metadata required from a stored route.
pub trait RouteMeta {
    fn method(&self) -> &str;
    fn pattern(&self) -> &RoutePattern;
}

/// Result of resolving a request path + method against the route table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Found { index: usize, head_as_get: bool },
    AutoOptions,
    MethodNotAllowed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    pub outcome: Outcome,
    pub params: Vec<(String, String)>,
    pub allowed: Vec<String>,
}

fn standard_method_rank(method: &str) -> Option<u8> {
    match method {
        "GET" => Some(0),
        "HEAD" => Some(1),
        "POST" => Some(2),
        "PUT" => Some(3),
        "PATCH" => Some(4),
        "DELETE" => Some(5),
        "OPTIONS" => Some(6),
        _ => None,
    }
}

fn allowed_methods<R: RouteMeta>(routes: &[R], group: &[usize]) -> Vec<String> {
    let mut methods: Vec<String> = Vec::new();
    for &index in group {
        let method = routes[index].method();
        if !methods.iter().any(|existing| existing == method) {
            methods.push(method.to_string());
        }
    }
    if methods.iter().any(|method| method == "GET")
        && !methods.iter().any(|method| method == "HEAD")
    {
        methods.push("HEAD".to_string());
    }
    if !methods.iter().any(|method| method == "OPTIONS") {
        methods.push("OPTIONS".to_string());
    }
    methods.sort_by(
        |a, b| match (standard_method_rank(a), standard_method_rank(b)) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => a.cmp(b),
        },
    );
    methods
}

/// Resolve a request against the flat route table.
///
/// Path matching happens first (most specific matching pattern wins, ties go
/// to the earliest registered pattern); then the method is checked. `HEAD`
/// falls back to a `GET` route, and `OPTIONS` is answered automatically
/// when no explicit handler exists.
pub fn resolve<R: RouteMeta>(
    routes: &[R],
    method: &str,
    segments: &[String],
) -> Option<Resolution> {
    let mut best: Option<(usize, Vec<(String, String)>)> = None;
    for (index, route) in routes.iter().enumerate() {
        let pattern = route.pattern();
        let Some(params) = pattern.match_segments(segments) else {
            continue;
        };
        match &best {
            None => best = Some((index, params)),
            Some((best_index, _)) => {
                let best_pattern = routes[*best_index].pattern();
                match compare_specificity(pattern, best_pattern) {
                    Ordering::Greater => best = Some((index, params)),
                    Ordering::Equal if pattern.raw == best_pattern.raw => {}
                    Ordering::Equal | Ordering::Less => {}
                }
            }
        }
    }
    let (best_index, params) = best?;
    let best_raw = routes[best_index].pattern().raw.clone();
    let group: Vec<usize> = routes
        .iter()
        .enumerate()
        .filter(|(_, route)| route.pattern().raw == best_raw)
        .map(|(index, _)| index)
        .collect();
    let allowed = allowed_methods(routes, &group);
    for &index in &group {
        if routes[index].method() == method {
            return Some(Resolution {
                outcome: Outcome::Found {
                    index,
                    head_as_get: false,
                },
                params,
                allowed,
            });
        }
    }
    if method == "HEAD" {
        for &index in &group {
            if routes[index].method() == "GET" {
                return Some(Resolution {
                    outcome: Outcome::Found {
                        index,
                        head_as_get: true,
                    },
                    params,
                    allowed,
                });
            }
        }
    }
    if method == "OPTIONS" {
        return Some(Resolution {
            outcome: Outcome::AutoOptions,
            params,
            allowed,
        });
    }
    Some(Resolution {
        outcome: Outcome::MethodNotAllowed,
        params,
        allowed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestRoute {
        method: String,
        pattern: RoutePattern,
    }

    impl RouteMeta for TestRoute {
        fn method(&self) -> &str {
            &self.method
        }
        fn pattern(&self) -> &RoutePattern {
            &self.pattern
        }
    }

    fn route(method: &str, pattern: &str) -> TestRoute {
        TestRoute {
            method: method.to_string(),
            pattern: parse_pattern(pattern).expect("valid pattern"),
        }
    }

    fn segments(path: &str) -> Vec<String> {
        decode_request_segments(path)
    }

    #[test]
    fn parses_and_canonicalizes_patterns() {
        assert_eq!(parse_pattern("/").unwrap().raw, "/");
        assert_eq!(parse_pattern("//users//").unwrap().raw, "/users");
        assert_eq!(parse_pattern("/users/:id").unwrap().raw, "/users/:id");
        assert_eq!(parse_pattern("/users/{id}").unwrap().raw, "/users/:id");
        assert_eq!(parse_pattern("/files/*path").unwrap().raw, "/files/*path");
        assert_eq!(parse_pattern("/files/{*path}").unwrap().raw, "/files/*path");
        assert_eq!(parse_pattern("/a/:x/b/*rest").unwrap().segments.len(), 4);
    }

    #[test]
    fn rejects_invalid_patterns() {
        assert!(parse_pattern("users").is_err());
        assert!(parse_pattern("/users/:id?x=1").is_err());
        assert!(parse_pattern("/users/:").is_err());
        assert!(parse_pattern("/users/:1abc").is_err());
        assert!(parse_pattern("/users/:id/posts/:id").is_err());
        assert!(parse_pattern("/a/*rest/b").is_err());
        assert!(parse_pattern("/a/{*rest}/b").is_err());
        assert!(parse_pattern("/a/pre*fix").is_err());
    }

    #[test]
    fn matches_static_params_and_wildcards() {
        let static_route = parse_pattern("/users/me").unwrap();
        let param_route = parse_pattern("/users/:id").unwrap();
        let wildcard_route = parse_pattern("/files/*path").unwrap();
        assert!(
            static_route
                .match_segments(&segments("/users/me"))
                .is_some()
        );
        assert!(
            static_route
                .match_segments(&segments("/users/you"))
                .is_none()
        );
        assert_eq!(
            param_route.match_segments(&segments("/users/42")).unwrap(),
            vec![("id".to_string(), "42".to_string())]
        );
        assert_eq!(
            wildcard_route
                .match_segments(&segments("/files/a/b/c.txt"))
                .unwrap(),
            vec![("path".to_string(), "a/b/c.txt".to_string())]
        );
        assert_eq!(
            wildcard_route.match_segments(&segments("/files")).unwrap(),
            vec![("path".to_string(), "".to_string())]
        );
        assert!(
            wildcard_route
                .match_segments(&segments("/other/a"))
                .is_none()
        );
    }

    #[test]
    fn decodes_percent_escaped_segments() {
        assert_eq!(
            segments("/users/Ada%20Lovelace/caf%C3%A9"),
            vec![
                "users".to_string(),
                "Ada Lovelace".to_string(),
                "café".to_string()
            ]
        );
        assert_eq!(normalize_request_path(&segments("/a//b/")), "/a/b");
    }

    #[test]
    fn prefers_static_then_param_then_wildcard() {
        let routes = vec![
            route("GET", "/users/*rest"),
            route("GET", "/users/:id"),
            route("GET", "/users/me"),
        ];
        let picked = resolve(&routes, "GET", &segments("/users/me")).unwrap();
        assert_eq!(
            picked.outcome,
            Outcome::Found {
                index: 2,
                head_as_get: false
            }
        );
        let picked = resolve(&routes, "GET", &segments("/users/42")).unwrap();
        assert_eq!(
            picked.outcome,
            Outcome::Found {
                index: 1,
                head_as_get: false
            }
        );
        assert_eq!(picked.params, vec![("id".to_string(), "42".to_string())]);
        let picked = resolve(&routes, "GET", &segments("/users/42/posts")).unwrap();
        assert_eq!(
            picked.outcome,
            Outcome::Found {
                index: 0,
                head_as_get: false
            }
        );
        assert_eq!(
            picked.params,
            vec![("rest".to_string(), "42/posts".to_string())]
        );
    }

    #[test]
    fn exact_route_beats_trailing_wildcard() {
        let routes = vec![route("GET", "/a/*rest"), route("GET", "/a/:id")];
        let picked = resolve(&routes, "GET", &segments("/a/x")).unwrap();
        assert_eq!(
            picked.outcome,
            Outcome::Found {
                index: 1,
                head_as_get: false
            }
        );
        let routes = vec![route("GET", "/a/*rest"), route("GET", "/a")];
        let picked = resolve(&routes, "GET", &segments("/a")).unwrap();
        assert_eq!(
            picked.outcome,
            Outcome::Found {
                index: 1,
                head_as_get: false
            }
        );
    }

    #[test]
    fn equal_specificity_keeps_first_registered() {
        let routes = vec![route("GET", "/users/:id"), route("GET", "/users/:name")];
        let picked = resolve(&routes, "GET", &segments("/users/7")).unwrap();
        assert_eq!(
            picked.outcome,
            Outcome::Found {
                index: 0,
                head_as_get: false
            }
        );
        assert_eq!(picked.params[0].0, "id");
    }

    #[test]
    fn method_resolution_head_options_and_405() {
        let routes = vec![
            route("GET", "/items/:id"),
            route("POST", "/items/:id"),
            route("DELETE", "/other"),
        ];
        let picked = resolve(&routes, "POST", &segments("/items/1")).unwrap();
        assert_eq!(
            picked.outcome,
            Outcome::Found {
                index: 1,
                head_as_get: false
            }
        );

        let picked = resolve(&routes, "HEAD", &segments("/items/1")).unwrap();
        assert_eq!(
            picked.outcome,
            Outcome::Found {
                index: 0,
                head_as_get: true
            }
        );

        let picked = resolve(&routes, "OPTIONS", &segments("/items/1")).unwrap();
        assert_eq!(picked.outcome, Outcome::AutoOptions);
        assert_eq!(picked.allowed, vec!["GET", "HEAD", "POST", "OPTIONS"]);

        let picked = resolve(&routes, "PUT", &segments("/items/1")).unwrap();
        assert_eq!(picked.outcome, Outcome::MethodNotAllowed);
        assert_eq!(picked.allowed, vec!["GET", "HEAD", "POST", "OPTIONS"]);
        assert_eq!(picked.params, vec![("id".to_string(), "1".to_string())]);
    }

    #[test]
    fn explicit_head_and_options_routes_win() {
        let routes = vec![
            route("GET", "/x"),
            route("HEAD", "/x"),
            route("OPTIONS", "/x"),
        ];
        assert_eq!(
            resolve(&routes, "HEAD", &segments("/x")).unwrap().outcome,
            Outcome::Found {
                index: 1,
                head_as_get: false
            }
        );
        assert_eq!(
            resolve(&routes, "OPTIONS", &segments("/x"))
                .unwrap()
                .outcome,
            Outcome::Found {
                index: 2,
                head_as_get: false
            }
        );
    }

    #[test]
    fn unmatched_path_returns_none() {
        let routes = vec![route("GET", "/x/:id")];
        assert!(resolve(&routes, "GET", &segments("/y/1")).is_none());
        assert!(resolve(&routes, "GET", &segments("/x/1/2")).is_none());
    }
}
