use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::ExitCode;

use serde_json::Value;

const METHODS: &[&str] = &["get", "post", "put", "patch", "delete", "head", "options"];

fn normalize_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut chars = path.chars();
    while let Some(ch) = chars.next() {
        if ch == '{' {
            out.push('{');
            out.push('}');
            for next in chars.by_ref() {
                if next == '}' {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    if out.len() > 1 {
        while out.ends_with('/') {
            out.pop();
        }
    }
    out
}

fn extract_string_literal(input: &str) -> Option<(String, usize)> {
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'"' {
        return None;
    }
    i += 1;
    let mut value = String::new();
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => {
                i += 1;
                value.push(bytes[i] as char);
            }
            b'"' => return Some((value, i + 1)),
            byte => value.push(byte as char),
        }
        i += 1;
    }
    None
}

fn extract_route_blocks(source: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut cursor = 0;
    while let Some(relative) = source[cursor..].find(".route(") {
        let start = cursor + relative + ".route(".len();
        let bytes = source.as_bytes();
        let mut index = start;
        let mut depth = 1usize;
        let mut in_string = false;
        let mut escaped = false;
        while index < bytes.len() && depth > 0 {
            let ch = bytes[index];
            if in_string {
                if escaped {
                    escaped = false;
                } else if ch == b'\\' {
                    escaped = true;
                } else if ch == b'"' {
                    in_string = false;
                }
            } else {
                match ch {
                    b'"' => in_string = true,
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
            }
            index += 1;
        }
        blocks.push(source[start..index - 1].to_string());
        cursor = index;
    }
    blocks
}

fn methods_in_route(rest: &str) -> BTreeSet<String> {
    let bytes = rest.as_bytes();
    let mut out = BTreeSet::new();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    while i < bytes.len() {
        let ch = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == b'\\' {
                escaped = true;
            } else if ch == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match ch {
            b'"' => {
                in_string = true;
                i += 1;
            }
            b'(' => {
                if depth == 0 {
                    let slice = &rest[..i];
                    let trimmed = slice.trim_end();
                    if let Some(method) = METHODS.iter().find(|method| {
                        trimmed.ends_with(**method)
                            && trimmed[..trimmed.len() - method.len()]
                                .chars()
                                .last()
                                .map(|ch| !ch.is_ascii_alphanumeric() && ch != '_')
                                .unwrap_or(true)
                    }) {
                        out.insert((*method).to_string());
                    }
                }
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            _ => i += 1,
        }
    }
    out
}

fn rust_routes(source: &str) -> BTreeSet<(String, String)> {
    let mut routes = BTreeSet::new();
    for block in extract_route_blocks(source) {
        let Some((path, consumed)) = extract_string_literal(&block) else {
            continue;
        };
        let rest = &block[consumed..];
        for method in methods_in_route(rest) {
            routes.insert((normalize_path(&path), method));
        }
    }
    routes
}

fn spec_routes(spec: &Value) -> BTreeSet<(String, String)> {
    let base = spec
        .get("servers")
        .and_then(Value::as_array)
        .and_then(|servers| servers.first())
        .and_then(|server| server.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim_end_matches('/')
        .to_string();
    let mut routes = BTreeSet::new();
    if let Some(paths) = spec.get("paths").and_then(Value::as_object) {
        for (path, operations) in paths {
            let prefixed = !base.is_empty()
                && (path.as_str() == base.as_str() || path.starts_with(&format!("{base}/")));
            let full = if base.is_empty() || prefixed {
                path.clone()
            } else {
                format!("{base}{path}")
            };
            let normalized = normalize_path(&full);
            if let Some(operations) = operations.as_object() {
                for method in operations.keys() {
                    let method = method.to_ascii_lowercase();
                    if METHODS.contains(&method.as_str()) {
                        routes.insert((normalized.clone(), method));
                    }
                }
            }
        }
    }
    routes
}

fn classify_extra(
    path: &str,
    method: &str,
    spec_routes: &BTreeSet<(String, String)>,
    spec_paths: &BTreeSet<String>,
) -> &'static str {
    if !path.starts_with("/api/") && path != "/api" {
        return "static/transport";
    }
    if path == "/api/socket.io" {
        return "transport";
    }
    if path.starts_with("/api/test/") {
        return "test-only";
    }
    if path == "/api/uploads" && method == "options" {
        return "protocol";
    }
    if spec_paths.contains(path) {
        return "compatibility-alias";
    }
    if spec_routes.contains(&(path.to_string(), method.to_string())) {
        return "duplicate";
    }
    "unexpected"
}


fn resolve_json_pointer<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    let pointer = reference.strip_prefix("#/")?;
    let mut current = root;
    for part in pointer.split('/') {
        let key = part.replace("~1", "/").replace("~0", "~");
        current = current.get(&key)?;
    }
    Some(current)
}

fn collect_refs<'a>(value: &'a Value, refs: &mut Vec<&'a str>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(reference)) = map.get("$ref") {
                refs.push(reference.as_str());
            }
            for item in map.values() {
                collect_refs(item, refs);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_refs(item, refs);
            }
        }
        _ => {}
    }
}

fn validate_spec(spec: &Value) -> (usize, usize, Vec<String>) {
    let mut errors = Vec::new();
    let mut refs = Vec::new();
    collect_refs(spec, &mut refs);
    for reference in &refs {
        if !reference.starts_with("#/") {
            errors.push(format!("Unsupported external $ref: {reference}"));
            continue;
        }
        if resolve_json_pointer(spec, reference).is_none() {
            errors.push(format!("Unresolved $ref: {reference}"));
        }
    }
    let schemes: BTreeSet<String> = spec
        .pointer("/components/securitySchemes")
        .and_then(Value::as_object)
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default();
    let mut operation_ids = BTreeSet::new();
    let mut operations = 0usize;
    if let Some(paths) = spec.get("paths").and_then(Value::as_object) {
        for (path, item) in paths {
            let Some(operations_map) = item.as_object() else {
                continue;
            };
            for (method, operation) in operations_map {
                if !METHODS.contains(&method.as_str()) {
                    continue;
                }
                let Some(operation) = operation.as_object() else {
                    continue;
                };
                operations += 1;
                match operation.get("operationId").and_then(Value::as_str) {
                    Some(id) if !id.is_empty() => {
                        if !operation_ids.insert(id.to_string()) {
                            errors.push(format!("Duplicate operationId {id} at {method} {path}"));
                        }
                    }
                    _ => errors.push(format!("Missing operationId at {method} {path}")),
                }
                let responses = operation.get("responses").and_then(Value::as_object);
                match responses {
                    Some(responses) if !responses.is_empty() => {
                        if !responses.keys().any(|code| code.starts_with('2')) {
                            errors.push(format!("No 2xx response at {method} {path}"));
                        }
                    }
                    _ => errors.push(format!("Missing responses at {method} {path}")),
                }
                if let Some(security) = operation.get("security").and_then(Value::as_array) {
                    for requirement in security {
                        if let Some(requirement) = requirement.as_object() {
                            for name in requirement.keys() {
                                if !schemes.contains(name) {
                                    errors.push(format!(
                                        "Unknown security scheme {name} at {method} {path}"
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    (refs.len(), operations, errors)
}

fn main() -> ExitCode {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir.join("../../..");
    let spec_path = std::env::var("IMMICH_OPENAPI_SPEC")
        .map(PathBuf::from)
        .unwrap_or_else(|_| root.join("open-api/immich-openapi-specs.json"));
    let server_src = std::env::var("IMMICH_SERVER_MAIN_RS")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest_dir.join("../immich-server/src/main.rs"));

    let spec_text = match std::fs::read_to_string(&spec_path) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("Failed to read OpenAPI spec {}: {error}", spec_path.display());
            return ExitCode::from(2);
        }
    };
    let spec: Value = match serde_json::from_str(&spec_text) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("Failed to parse OpenAPI spec {}: {error}", spec_path.display());
            return ExitCode::from(2);
        }
    };
    let source = match std::fs::read_to_string(&server_src) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("Failed to read server routes {}: {error}", server_src.display());
            return ExitCode::from(2);
        }
    };

    let (ref_count, operation_count, spec_errors) = validate_spec(&spec);
    if spec_errors.is_empty() {
        println!("Spec validation: {ref_count} refs, {operation_count} operations, {operation_count} operationIds");
    } else {
        eprintln!("Spec validation failed with {} error(s):", spec_errors.len());
        for error in &spec_errors {
            eprintln!("  {error}");
        }
        return ExitCode::FAILURE;
    }
    let spec = spec_routes(&spec);
    let rust = rust_routes(&source);
    let spec_paths: BTreeSet<String> = spec.iter().map(|(path, _)| path.clone()).collect();
    let missing: Vec<_> = spec.difference(&rust).cloned().collect();
    let extra: Vec<_> = rust.difference(&spec).cloned().collect();

    let mut extra_by_kind: BTreeMap<&'static str, Vec<(String, String)>> = BTreeMap::new();
    for (path, method) in extra {
        let kind = classify_extra(&path, &method, &spec, &spec_paths);
        extra_by_kind.entry(kind).or_default().push((path, method));
    }

    let mut unexpected = 0usize;
    println!(
        "OpenAPI contract: {} spec routes, {} Rust routes",
        spec.len(),
        rust.len()
    );
    if missing.is_empty() {
        println!("Missing routes: 0");
    } else {
        println!("Missing routes: {}", missing.len());
        for (path, method) in &missing {
            println!("  MISSING {} {}", method.to_uppercase(), path);
        }
    }
    for (kind, routes) in &extra_by_kind {
        println!("Extra routes [{}]: {}", kind, routes.len());
        if *kind == "unexpected" {
            unexpected += routes.len();
        }
        for (path, method) in routes {
            println!("  EXTRA   {} {} ({})", method.to_uppercase(), path, kind);
        }
    }

    if missing.is_empty() && unexpected == 0 {
        println!("Contract check passed");
        ExitCode::SUCCESS
    } else {
        eprintln!("Contract check failed: {} missing, {} unexpected extra", missing.len(), unexpected);
        ExitCode::FAILURE
    }
}
