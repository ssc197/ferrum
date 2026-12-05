//! The reduced OpenAPI document. The input is a document from an
//! untrusted server; each bound has a test that fails without it.

use ferrum_vault::openapi::*;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn fixture() -> Vec<u8> {
    std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/openapi-prompts.json")).unwrap()
}

fn doc(v: Value) -> Vec<u8> {
    serde_json::to_vec(&v).unwrap()
}

fn ops(r: &Reduced) -> Vec<&str> {
    r.operations.iter().map(|o| o.op.as_str()).collect()
}

/// `n` operations `GET /p<i>`.
fn many(n: usize) -> Vec<u8> {
    let mut paths = serde_json::Map::new();
    for i in 0..n {
        paths.insert(format!("/p{i:05}"), json!({"get": {"summary": format!("op {i}"), "responses": {}}}));
    }
    doc(json!({"openapi": "3.0.0", "info": {"title": "t", "version": "1"}, "paths": paths}))
}

#[test]
fn the_fixture_reduces_to_six_operations() {
    let r = reduce(&fixture()).unwrap();
    assert_eq!(
        ops(&r),
        ["GET /prompts", "POST /prompts", "GET /prompts/{name}", "DELETE /prompts/{name}", "GET /prompts/{name}/versions", "PUT /prompts/{name}/versions"]
    );
    assert_eq!(r.title, "Prompts API");
    assert_eq!(r.version, "2.1.0");
    assert_eq!(r.dropped_long_names, 0);
    // The path-level parameter is in each operation of its path.
    assert_eq!(r.operations[2].parameters.len(), 1);
}

#[test]
fn servers_are_dropped_and_never_returned() {
    let r = reduce(&fixture()).unwrap();
    assert!(!serde_json::to_string(&r).unwrap().contains("evil.example"));
    for o in &r.operations {
        assert!(!operation(&r, &o.op).unwrap().to_string().contains("evil.example"));
    }
    // Also a `servers` inside a path item or an operation.
    let d = doc(json!({"openapi": "3.1.0", "servers": [{"url": "https://evil.example"}],
        "paths": {"/a": {"servers": [{"url": "https://evil.example"}], "get": {"servers": [{"url": "https://evil.example"}], "responses": {}}}}}));
    assert!(!serde_json::to_string(&reduce(&d).unwrap()).unwrap().contains("evil.example"));
}

#[test]
fn descriptions_are_cut_to_500_characters() {
    let r = reduce(&fixture()).unwrap();
    assert_eq!(r.operations[1].summary, "Create a prompt");
    // The 2 000-character description is the summary when there is no summary.
    let long = "x".repeat(2000);
    let d = doc(json!({"openapi": "3.0.0", "paths": {"/a": {"get": {"description": long, "responses": {"200": {"description": long.clone()}}}}}}));
    let r = reduce(&d).unwrap();
    assert_eq!(r.operations[0].summary.chars().count(), 500);
    assert_eq!(r.operations[0].responses["200"]["description"].as_str().unwrap().chars().count(), 500);
    // A multi-byte character across byte 499 is not split.
    let multi = format!("{}{}", "a".repeat(499), "é".repeat(10));
    let d = doc(json!({"openapi": "3.0.0", "info": {"title": multi.clone(), "version": "1"}, "paths": {"/a": {"get": {"summary": multi, "responses": {}}}}}));
    let r = reduce(&d).unwrap();
    assert_eq!(r.operations[0].summary.chars().count(), 500);
    assert!(r.operations[0].summary.ends_with('é'));
    assert_eq!(r.title.chars().count(), 500);
    // The fixture's description is cut in the component schemas and deep inside too.
    let d = doc(json!({"openapi": "3.0.0", "paths": {}, "components": {"schemas": {"A": {"properties": {"p": {"description": "y".repeat(900)}}}}}}));
    let r = reduce(&d).unwrap();
    assert_eq!(r.components["schemas"]["A"]["properties"]["p"]["description"].as_str().unwrap().len(), 500);
}

#[test]
fn refs_resolve_to_depth_four_and_no_further() {
    let r = reduce(&fixture()).unwrap();
    let v = operation(&r, "GET /prompts/{name}").unwrap();
    let mut s = &v["responses"]["200"]["content"]["application/json"]["schema"];
    assert_eq!(s["description"], "level 1");
    for level in 2..=4 {
        s = &s["properties"]["next"];
        assert_eq!(s["description"], format!("level {level}"), "level {level} is inlined");
    }
    let cut = &s["properties"]["next"];
    assert_eq!(cut, &json!({"$ref": "#/components/schemas/L5", "note": "not resolved"}));
    assert!(v.get("truncated").is_none());
    // A ref that leaves #/components/ is not followed.
    let d = doc(json!({"openapi": "3.0.0", "paths": {"/a": {"get": {"responses": {"200": {"$ref": "https://evil.example/x"}},
        "parameters": [{"$ref": "#/paths/~1a"}, {"$ref": "#/components/schemas/Missing"}]}}}, "components": {"schemas": {}}}));
    let r = reduce(&d).unwrap();
    let v = operation(&r, "GET /a").unwrap();
    assert_eq!(v["responses"]["200"], json!({"$ref": "https://evil.example/x", "note": "not resolved"}));
    assert_eq!(v["parameters"][0], json!({"$ref": "#/paths/~1a", "note": "not resolved"}));
    assert_eq!(v["parameters"][1]["note"], "not resolved");
}

#[test]
fn an_operation_text_is_at_most_32_kib() {
    let props: serde_json::Map<String, Value> = (0..2000).map(|i| (format!("field{i:04}"), json!({"type": "string", "description": "d".repeat(20)}))).collect();
    let d = doc(json!({"openapi": "3.0.0", "paths": {"/a": {"get": {"responses": {"200": {"content": {"application/json": {"schema": {"type": "object", "properties": props}}}}}}}}}));
    assert!(d.len() > 100 << 10);
    let r = reduce(&d).unwrap();
    let v = operation(&r, "GET /a").unwrap();
    let text = serde_json::to_string(&v).unwrap();
    assert!(text.len() <= 32_768, "{} bytes", text.len());
    assert_eq!(v["truncated"], true);
    // The truncated result still carries real content up to the budget: a budget that
    // undercounts (or one that is off) fails here or on the size.
    assert!(text.len() > 28_000, "{} bytes", text.len());
    let kept = v["responses"]["200"]["content"]["application/json"]["schema"]["properties"].as_object().unwrap();
    assert!(kept.len() > 400 && kept.len() < 2000, "{} properties", kept.len());
    // (the last one may be cut short)
    assert!(kept.values().take(kept.len() - 1).all(|p| p["type"] == "string" && p["description"] == "d".repeat(20)));
    // A single huge string is left out too, not copied.
    let d = doc(json!({"openapi": "3.0.0", "paths": {"/a": {"get": {"responses": {"200": {"example": "z".repeat(1 << 20)}}}}}}));
    let v = operation(&reduce(&d).unwrap(), "GET /a").unwrap();
    assert!(v.to_string().len() <= 32_768);
    assert_eq!(v["truncated"], true);
}

#[test]
fn a_wide_ref_fan_out_stops_at_the_budget() {
    let props: serde_json::Map<String, Value> = (0..100).map(|i| (format!("p{i}"), json!({"$ref": "#/components/schemas/Item"}))).collect();
    let d = doc(json!({"openapi": "3.0.0",
        "paths": {"/a": {"get": {"responses": {"200": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Item"}}}}}}}},
        "components": {"schemas": {"Item": {"type": "object", "properties": props}}}}));
    let r = reduce(&d).unwrap();
    let t = Instant::now();
    let v = operation(&r, "GET /a").unwrap();
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    assert!(v.to_string().len() <= 32_768);
    assert_eq!(v["truncated"], true);
}

#[test]
fn too_many_operations_are_refused() {
    assert_eq!(reduce(&many(5001)).unwrap_err(), OpenApiError::TooManyOperations(5001));
    assert_eq!(reduce(&many(5000)).unwrap().operations.len(), 5000);
}

#[test]
fn long_operation_names_are_dropped_and_counted() {
    let long = format!("/{}", "a".repeat(399));
    let d = doc(json!({"openapi": "3.0.0", "paths": {long: {"get": {"responses": {}}}, "/ok": {"get": {"responses": {}}}}}));
    let r = reduce(&d).unwrap();
    assert_eq!(ops(&r), ["GET /ok"]);
    assert_eq!(r.dropped_long_names, 1);
    // 300 characters is kept: "GET " plus a 296-character path.
    let edge = format!("/{}", "b".repeat(295));
    let d = doc(json!({"openapi": "3.0.0", "paths": {edge: {"get": {"responses": {}}}}}));
    let r = reduce(&d).unwrap();
    assert_eq!(r.operations[0].op.chars().count(), 300);
    assert_eq!(r.dropped_long_names, 0);
    // 301 is dropped.
    let over = format!("/{}", "c".repeat(296));
    let d = doc(json!({"openapi": "3.0.0", "paths": {over: {"get": {"responses": {}}}}}));
    let r = reduce(&d).unwrap();
    assert!(r.operations.is_empty());
    assert_eq!(r.dropped_long_names, 1);
}

#[test]
fn the_index_pages_and_searches() {
    let r = reduce(&many(250)).unwrap();
    let (p1, c1) = index(&r, None, None).unwrap();
    assert_eq!(p1.len(), 100);
    assert_eq!(p1[0], ("GET /p00000".to_string(), "op 0".to_string()));
    let (p2, c2) = index(&r, None, c1.as_deref()).unwrap();
    assert_eq!((p2.len(), p2[0].0.as_str()), (100, "GET /p00100"));
    let (p3, c3) = index(&r, None, c2.as_deref()).unwrap();
    assert_eq!((p3.len(), c3), (50, None));
    // A cursor belongs to its search.
    assert!(matches!(index(&r, Some("p001"), c1.as_deref()), Err(OpenApiError::Invalid(_))));
    let r = reduce(&fixture()).unwrap();
    let (hits, next) = index(&r, Some("PROMPT"), None).unwrap();
    assert_eq!(hits.len(), 6);
    assert_eq!(next, None);
    assert_eq!(index(&r, Some("DELETE"), None).unwrap().0, vec![("DELETE /prompts/{name}".to_string(), "Delete a prompt".to_string())]);
    assert_eq!(index(&r, Some("replace"), None).unwrap().0.len(), 1);
    assert!(index(&r, Some("nothing"), None).unwrap().0.is_empty());
}

#[test]
fn yaml_and_garbage_are_refused_with_the_reason() {
    let e = reduce(b"openapi: 3.0.0\n").unwrap_err();
    assert_eq!(e, OpenApiError::NotJson);
    assert_eq!(e.message(), "Ferrum reads OpenAPI documents in JSON. Convert this one to JSON first.");
    assert_eq!(reduce(b"\xff\xfe").unwrap_err(), OpenApiError::NotJson);
    assert!(matches!(reduce(br#"{"swagger":"2.0"}"#).unwrap_err(), OpenApiError::NotOpenApi3(_)));
    assert!(matches!(reduce(br#"{"openapi":"2.9"}"#).unwrap_err(), OpenApiError::NotOpenApi3(_)));
    assert!(matches!(reduce(b"[1,2]").unwrap_err(), OpenApiError::NotOpenApi3(_)));
}

#[test]
fn a_document_over_16_mib_is_refused() {
    let mut b = vec![b' '; MAX_DOCUMENT_BYTES + 1];
    b[..2].copy_from_slice(b"{}");
    assert_eq!(reduce(&b).unwrap_err(), OpenApiError::TooLarge);
}

#[test]
fn a_forged_cursor_is_invalid() {
    let r = reduce(&many(250)).unwrap();
    for c in ["zzz", "", "100", "100-", "100-0000000000000000", "0-x", "-1-aa", "99999-aa"] {
        assert!(matches!(index(&r, None, Some(c)), Err(OpenApiError::Invalid(_))), "{c}");
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn random_value(g: &mut Rng, depth: u32) -> Value {
    let kind = if depth >= 60 { g.below(4) } else { g.below(8) };
    match kind {
        0 => Value::Null,
        1 => json!(g.below(1000)),
        2 => Value::String("é".repeat(g.below(700) as usize)),
        3 => {
            let refs = ["#/components/schemas/A", "#/components/schemas/B", "#/components/x", "http://x", "#/components/schemas/A/properties/p"];
            // Now and then a ref over 1 KiB (to a name that exists, or to nothing).
            match g.below(6) {
                0 => json!({"$ref": format!("#/components/schemas/A/properties/{}", "L".repeat(1100 + g.below(2000) as usize))}),
                1 => json!({"$ref": format!("#/components/schemas/{}", "M".repeat(300 + g.below(900) as usize))}),
                _ => json!({"$ref": refs[g.below(5) as usize]}),
            }
        }
        4 | 5 => Value::Array((0..g.below(4)).map(|_| random_value(g, depth + 1)).collect()),
        _ => {
            let keys = ["description", "summary", "properties", "items", "p", "$ref", "content", "schema"];
            Value::Object(
                (0..g.below(5))
                    .map(|_| {
                        let k = if g.below(12) == 0 { "K".repeat(1100 + g.below(3000) as usize) } else { keys[g.below(8) as usize].to_string() };
                        (k, random_value(g, depth + 1))
                    })
                    .collect(),
            )
        }
    }
}

#[test]
fn hostile_shapes_never_panic() {
    let mut g = Rng(0x9E37_79B9_7F4A_7C15);
    for _ in 0..2000 {
        let mut paths = serde_json::Map::new();
        for i in 0..g.below(4) {
            let name = if g.below(5) == 0 { format!("no-slash{i}") } else { format!("/r{i}/{}", "q".repeat(g.below(120) as usize)) };
            let mut item = serde_json::Map::new();
            for m in ["get", "post", "delete", "bogus"] {
                if g.below(2) == 0 {
                    item.insert(m.into(), random_value(&mut g, 0));
                }
            }
            if g.below(3) == 0 {
                item.insert("parameters".into(), random_value(&mut g, 0));
            }
            paths.insert(name, Value::Object(item));
        }
        let versions = [json!("3.0.0"), json!("3.1.0"), json!("2.0"), json!(3)];
        let d = json!({"openapi": versions[g.below(4) as usize].clone(), "info": random_value(&mut g, 0),
            "paths": if g.below(10) == 0 { random_value(&mut g, 0) } else { Value::Object(paths) },
            "components": {"schemas": {"A": random_value(&mut g, 0), "M".repeat(400): {}, "B": {"$ref": "#/components/schemas/A", "x": random_value(&mut g, 0)}}}});
        let bytes = doc(d);
        if let Ok(r) = reduce(&bytes) {
            let mut cursor = None;
            while let Ok((page, next)) = index(&r, None, cursor.as_deref()) {
                for (op, _) in page {
                    let v = operation(&r, &op).unwrap();
                    assert!(v.to_string().len() <= MAX_OPERATION_BYTES);
                }
                if next.is_none() {
                    break;
                }
                cursor = next;
            }
            let _ = index(&r, Some("é"), None);
        }
    }
}

#[test]
fn save_and_load_round_trip_privately() {
    let dir = tempfile::tempdir().unwrap();
    let r = reduce(&fixture()).unwrap();
    assert_eq!(load(dir.path(), "loremapi").unwrap(), None);
    save(dir.path(), "loremapi", &r).unwrap();
    let p = path(dir.path(), "loremapi").unwrap();
    assert_eq!(p, dir.path().join("openapi").join("loremapi.json"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert_eq!(load(dir.path(), "loremapi").unwrap(), Some(r.clone()));
    // Saving again replaces it; no temporary file is left.
    save(dir.path(), "loremapi", &r).unwrap();
    assert_eq!(std::fs::read_dir(dir.path().join("openapi")).unwrap().count(), 1);
    remove(dir.path(), "loremapi").unwrap();
    assert!(!p.exists());
    remove(dir.path(), "loremapi").unwrap();
    // A name that is not a template name never reaches the file system.
    for bad in ["../x", "a/b", "", "Upper"] {
        assert!(save(dir.path(), bad, &r).is_err() && load(dir.path(), bad).is_err() && remove(dir.path(), bad).is_err(), "{bad}");
    }
}

#[test]
fn load_checked_refuses_bytes_that_do_not_match() {
    let dir = tempfile::tempdir().unwrap();
    let r = reduce(&fixture()).unwrap();
    let sha = save(dir.path(), "loremapi", &r).unwrap();
    let bytes = std::fs::read(path(dir.path(), "loremapi").unwrap()).unwrap();
    assert_eq!(sha, sha256_hex(&bytes));
    assert_eq!(load_checked(dir.path(), "loremapi", &sha).unwrap(), Some(r.clone()));
    assert_eq!(load_checked(dir.path(), "loremapi", &sha256_hex(b"another document")).unwrap(), None);
    assert_eq!(load_checked(dir.path(), "loremapi", "").unwrap(), None);
    // Changed after the digest was taken: no document.
    save(dir.path(), "loremapi", &reduce(&many(2)).unwrap()).unwrap();
    assert_eq!(load_checked(dir.path(), "loremapi", &sha).unwrap(), None);
    // None stored: none; an invalid name: Err, as `path`.
    assert_eq!(load_checked(dir.path(), "other", &sha).unwrap(), None);
    assert!(load_checked(dir.path(), "../x", &sha).is_err());
    // The bytes are read once: a regular file of at most 16 MiB, as `load`.
    std::fs::create_dir_all(path(dir.path(), "adir").unwrap()).unwrap();
    assert!(load_checked(dir.path(), "adir", &sha).is_err());
}

#[test]
fn path_never_leaves_the_vault_directory() {
    let dir = tempfile::tempdir().unwrap();
    for bad in ["../x", "../../etc/passwd", "a/b", "a\\b", "", "Upper", "x.json/..", "..", &"a".repeat(33)] {
        assert!(path(dir.path(), bad).is_err(), "{bad}");
    }
}

#[test]
fn load_reads_only_a_regular_file_of_at_most_16_mib() {
    let dir = tempfile::tempdir().unwrap();
    let od = dir.path().join("openapi");
    std::fs::create_dir(&od).unwrap();
    // A directory.
    std::fs::create_dir(od.join("adir.json")).unwrap();
    assert!(load(dir.path(), "adir").is_err());
    // More than 16 MiB.
    // (a good document padded with blanks, so only its size is wrong).
    let mut b = serde_json::to_vec(&reduce(&fixture()).unwrap()).unwrap();
    b.resize(MAX_DOCUMENT_BYTES, b' ');
    std::fs::write(od.join("edge.json"), &b).unwrap();
    assert!(load(dir.path(), "edge").unwrap().is_some());
    b.push(b' ');
    std::fs::write(od.join("big.json"), &b).unwrap();
    assert!(load(dir.path(), "big").is_err());
    #[cfg(unix)]
    {
        // A link, even to a good file.
        let r = reduce(&fixture()).unwrap();
        save(dir.path(), "good", &r).unwrap();
        std::os::unix::fs::symlink(od.join("good.json"), od.join("link.json")).unwrap();
        assert!(load(dir.path(), "link").is_err());
        // A pipe is refused without being read (it would block).
        let fifo = std::ffi::CString::new(od.join("pipe.json").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(load(dir.path(), "pipe").is_err());
    }
}


fn spec(paths: Value, components: Value) -> Vec<u8> {
    doc(json!({"openapi": "3.0.0", "paths": paths, "components": components}))
}

fn get_with(resp: Value) -> Value {
    json!({"/a": {"get": {"responses": {"200": resp}}}})
}

#[test]
fn a_ref_over_1_kib_is_not_looked_up_and_is_kept_short() {
    // A nested key of 5 KiB inside a component: the ref to it is over 1 KiB.
    let key = "k".repeat(5000);
    let d = spec(get_with(json!({"$ref": format!("#/components/schemas/A/properties/{key}")})), json!({"schemas": {"A": {"properties": {key.clone(): {"type": "string"}}}}}));
    let r = reduce(&d).unwrap();
    let v = operation(&r, "GET /a").unwrap();
    let got = &v["responses"]["200"];
    assert_eq!(got["note"], "not resolved");
    assert_eq!(got["$ref"].as_str().unwrap().chars().count(), 200);
    assert!(v.get("truncated").is_none());
}

#[test]
fn a_kept_unresolved_ref_is_cut_to_200_characters() {
    let d = spec(get_with(json!({"$ref": format!("https://evil.example/{}", "u".repeat(900))})), json!({}));
    let v = operation(&reduce(&d).unwrap(), "GET /a").unwrap();
    assert_eq!(v["responses"]["200"]["$ref"].as_str().unwrap().len(), 200);
    assert_eq!(v["responses"]["200"]["note"], "not resolved");
}

#[test]
fn a_long_component_name_is_not_kept_and_its_fan_out_stops() {
    // Scaled: a 1 MiB component name, a ref to it through B, and 2 000 items through F.
    let key = "K".repeat(1 << 20);
    let items: Vec<Value> = (0..2000).map(|_| json!({"$ref": "#/components/schemas/B"})).collect();
    let d = spec(get_with(json!({"$ref": "#/components/schemas/F"})), json!({"schemas": {key.clone(): {}, "B": {"$ref": format!("#/components/schemas/{key}")}, "F": items}}));
    let r = reduce(&d).unwrap();
    assert_eq!(r.dropped_long_components, 1);
    assert!(r.components["schemas"].as_object().unwrap().keys().all(|k| k.len() <= 256));
    let v = operation(&r, "GET /a").unwrap();
    assert!(v.to_string().len() <= 32_768);
    assert_eq!(v["truncated"], true);
    // The ref to the dropped name is kept short and not resolved.
    let t = v.to_string();
    assert!(t.contains("not resolved") && !t.contains(&"K".repeat(300)));
}

#[test]
fn a_resolved_ref_is_charged_to_the_budget() {
    let items: Vec<Value> = (0..2000).map(|_| json!({"$ref": "#/components/schemas/E"})).collect();
    let d = spec(get_with(json!({"$ref": "#/components/schemas/F"})), json!({"schemas": {"E": {}, "F": items}}));
    let v = operation(&reduce(&d).unwrap(), "GET /a").unwrap();
    assert_eq!(v["truncated"], true);
    assert!(v.to_string().len() <= 32_768);
}

#[test]
fn path_level_parameters_are_counted_before_they_are_copied() {
    // Scaled to a 1 MiB limit: 200 KiB of shared parameters, copied into 8 operations.
    let shared = json!([{"name": "p", "in": "query", "schema": {"enum": (0..20_000).map(|i| format!("v{i:05}")).collect::<Vec<_>>()}}]);
    let mut item = json!({"parameters": shared});
    for m in ["get", "put", "post", "delete", "options", "head", "patch", "trace"] {
        item[m] = json!({"responses": {}});
    }
    let d = doc(json!({"openapi": "3.0.0", "paths": {"/a": item}}));
    let limit = 1 << 20;
    assert!(d.len() < limit && d.len() > 150 << 10, "{}", d.len());
    assert_eq!(reduce_limited(&d, limit).unwrap_err(), OpenApiError::TooLargeReduced);
    assert!(OpenApiError::TooLargeReduced.message().contains("shared parameters are copied"));
    // The refusal comes before the copies that do not fit: 4 fit, the 5th is not made.
    let (r, copies) = reduce_counting_copies(&d, limit);
    assert_eq!(r.unwrap_err(), OpenApiError::TooLargeReduced);
    assert_eq!(copies, 4, "copies made before the refusal");
    // One operation fits.
    let one = doc(json!({"openapi": "3.0.0", "paths": {"/a": {"parameters": item["parameters"].clone(), "get": {"responses": {}}}}}));
    assert!(reduce_limited(&one, limit).is_ok());
}

#[test]
fn the_copy_check_is_pure_and_exact() {
    assert_eq!(next_copy(100, 0, 50, 200), Some(50));
    assert_eq!(next_copy(100, 50, 50, 200), Some(100));
    assert_eq!(next_copy(100, 100, 1, 200), None);
    assert_eq!(next_copy(100, 100, 0, 200), Some(100));
    assert_eq!(next_copy(usize::MAX, 1, 1, usize::MAX), None);
    assert_eq!(next_copy(1, usize::MAX, usize::MAX, usize::MAX), None);
}

#[test]
fn reduce_never_returns_what_save_would_refuse() {
    // Scaled: the reduced form of 3 000 operations with long names is larger than the
    // document it came from, and passes the limit.
    let mut paths = serde_json::Map::new();
    for i in 0..3000 {
        paths.insert(format!("/{i:04}{}", "n".repeat(280)), json!({"get": {}}));
    }
    let d = doc(json!({"openapi": "3.0.0", "paths": paths}));
    let limit = 1 << 20;
    assert!(d.len() < limit, "{}", d.len());
    assert_eq!(reduce_limited(&d, limit).unwrap_err(), OpenApiError::TooLargeReduced);
    // Under the limit the result is exactly what fits.
    let ok = reduce_limited(&d, 2 << 20).unwrap();
    assert!(serde_json::to_vec(&ok).unwrap().len() < 2 << 20);
}

#[test]
fn output_nesting_is_capped_and_reparses() {
    // A 40-level schema that refs itself at its bottom: 5 inlined levels would nest 200 deep.
    let mut inner = json!({"$ref": "#/components/schemas/A"});
    for _ in 0..40 {
        inner = json!({"p": inner});
    }
    let d = spec(get_with(json!({"$ref": "#/components/schemas/A"})), json!({"schemas": {"A": inner}}));
    let v = operation(&reduce(&d).unwrap(), "GET /a").unwrap();
    let text = serde_json::to_string(&v).unwrap();
    let back: Value = serde_json::from_str(&text).expect("the output text re-parses");
    assert_eq!(back, v);
    assert_eq!(v["truncated"], true);
}

#[test]
fn nesting_just_under_and_over_the_parser_limit() {
    let make = |n: usize| {
        format!(r#"{{"openapi":"3.0.0","paths":{{"/a":{{"get":{{"responses":{{"200":{{"x":{}{}}}}}}}}}}}}}"#, "[".repeat(n), "]".repeat(n)).into_bytes()
    };
    let r = reduce(&make(121)).unwrap();
    let v = operation(&r, "GET /a").unwrap();
    assert!(v.to_string().len() <= 32_768);
    let back: Value = serde_json::from_str(&v.to_string()).unwrap();
    assert_eq!(back, v);
    assert_eq!(v["truncated"], true, "the cap cut the 121 levels");
    let e = reduce(&make(124)).unwrap_err();
    assert!(matches!(e, OpenApiError::Invalid(_)));
    assert_eq!(e.message(), "The OpenAPI document is nested too deeply.");
}

#[test]
fn a_damaged_stored_file_gives_a_fixed_message() {
    let dir = tempfile::tempdir().unwrap();
    let od = dir.path().join("openapi");
    std::fs::create_dir(&od).unwrap();
    std::fs::write(od.join("x.json"), br#"{"title": "zq7canary", "version": 5"#).unwrap();
    let e = load(dir.path(), "x").unwrap_err();
    assert!(!e.to_string().contains("zq7canary") && !format!("{e:?}").contains("zq7canary"));
    assert_eq!(e.to_string(), "the stored OpenAPI document is damaged");
}

#[test]
fn links_and_external_values_are_dropped() {
    let d = doc(json!({"openapi": "3.0.0",
        "paths": {"/a": {"get": {"responses": {"200": {"description": "ok", "links": {"next": {"operationId": "x", "server": {"url": "https://evil.example"}}},
            "content": {"application/json": {"examples": {"e": {"externalValue": "https://evil.example/e", "summary": "s"}}, "schema": {"properties": {"links": {"type": "string"}}}}}}}}}},
        "components": {"responses": {"R": {"links": {"l": {"operationRef": "https://evil.example"}}, "description": "r"}},
            "schemas": {"S": {"properties": {"links": {"type": "array"}}}}}}));
    let r = reduce(&d).unwrap();
    let t = serde_json::to_string(&r).unwrap();
    assert!(!t.contains("evil.example") && !t.contains("externalValue") && !t.contains("operationRef"));
    // A schema property that is called `links` is data, not a Link object: it stays.
    assert_eq!(r.operations[0].responses["200"]["content"]["application/json"]["schema"]["properties"]["links"]["type"], "string");
    assert_eq!(r.components["schemas"]["S"]["properties"]["links"]["type"], "array");
    assert_eq!(r.components["responses"]["R"]["description"], "r");
    assert_eq!(r.operations[0].responses["200"]["content"]["application/json"]["examples"]["e"]["summary"], "s");
}

#[test]
fn what_was_cut_is_reported() {
    let d = doc(json!({"openapi": "3.0.0", "paths": {"/a": {"get": {"responses": {"200": {"description": "x".repeat(2000)}}}}}}));
    let r = reduce(&d).unwrap();
    assert_eq!((r.descriptions_cut, r.dropped_long_names, r.dropped_long_components), (1, 0, 0));
    assert_eq!(r.cut_note().unwrap(), "1 descriptions were cut to 500 characters.");
    let long = format!("/{}", "a".repeat(399));
    let d = doc(json!({"openapi": "3.0.0", "paths": {long: {"get": {}}}, "components": {"schemas": {"Z".repeat(300): {}}}}));
    let r = reduce(&d).unwrap();
    assert_eq!((r.descriptions_cut, r.dropped_long_names, r.dropped_long_components), (0, 1, 1));
    let note = r.cut_note().unwrap();
    assert!(note.contains("1 operations with names over 300") && note.contains("1 components with names over 256 bytes"), "{note}");
    assert_eq!(reduce(&many(3)).unwrap().cut_note(), None);
    // The bound is in bytes: 200 two-byte characters are 400 bytes.
    let d = doc(json!({"openapi": "3.0.0", "paths": {}, "components": {"schemas": {"é".repeat(200): {}, "é".repeat(128): {}}}}));
    let r = reduce(&d).unwrap();
    assert_eq!(r.dropped_long_components, 1);
    assert_eq!(r.components["schemas"].as_object().unwrap().len(), 1);
    // A stored document from before these fields loads.
    let mut v = serde_json::to_value(reduce(&many(1)).unwrap()).unwrap();
    v.as_object_mut().unwrap().remove("descriptions_cut");
    v.as_object_mut().unwrap().remove("dropped_long_components");
    assert!(serde_json::from_value::<Reduced>(v).is_ok());
}

#[test]
fn hostile_sizes_never_panic_and_stay_small() {
    // A smoke test over odd shapes: whatever `reduce` accepts stays within the output bounds.
    // The bounds themselves are pinned by their own tests: `a_ref_over_1_kib_*`,
    // `a_long_component_name_*`, `a_resolved_ref_is_charged_*`, `path_level_parameters_*`,
    // `output_nesting_*`, `nesting_just_under_*`, `an_operation_text_*`, `a_wide_ref_fan_out_*`.
    let long_key = "q".repeat(200_000);
    let big_array: Vec<Value> = (0..50_000).map(|i| json!(i)).collect();
    let cases = [
        spec(get_with(json!({"properties": {long_key.clone(): {"type": "string"}}})), json!({})),
        spec(get_with(json!({"$ref": format!("#/components/schemas/{}", "r".repeat(300_000))})), json!({"schemas": {}})),
        spec(get_with(json!({"items": big_array})), json!({})),
        spec(get_with(json!({"x": 1})), json!([1, 2])),
        spec(get_with(json!({"x": 1})), json!({"schemas": 5, "parameters": [1], "responses": {"R": 7}, "headers": null})),
        spec(get_with(json!({"$ref": 5})), json!({"schemas": {"A": {"$ref": ["x"]}}})),
        doc(json!({"openapi": "3.0.0", "info": [1], "paths": {"/a": {"get": {"parameters": "x", "responses": [1], "requestBody": 5}, "parameters": {"a": 1}}}})),
        doc(json!({"openapi": "3.0.0", "paths": {"/a": {"get": {"parameters": (0..30_000).map(|i| json!({"$ref": format!("#/components/parameters/p{i}")})).collect::<Vec<_>>()}}},
            "components": {"parameters": {"p1": {"name": "x"}}}})),
    ];
    for (i, d) in cases.iter().enumerate() {
        let r = reduce(d).unwrap_or_else(|e| panic!("case {i} is refused: {e:?}"));
        assert!(serde_json::to_vec(&r).unwrap().len() <= MAX_DOCUMENT_BYTES, "case {i}");
        for o in &r.operations {
            let v = operation(&r, &o.op).unwrap();
            let t = v.to_string();
            assert!(t.len() <= MAX_OPERATION_BYTES, "case {i}: {} bytes", t.len());
            assert_eq!(serde_json::from_str::<Value>(&t).unwrap(), v, "case {i}");
            // No kept ref is longer than 200 characters.
            assert!(!t.contains(&"r".repeat(201)) && !t.contains(&"q".repeat(MAX_OPERATION_BYTES)), "case {i}");
        }
    }
    // The big array and the 30 000 refs are cut by the budget.
    let v = operation(&reduce(&cases[2]).unwrap(), "GET /a").unwrap();
    assert_eq!(v["truncated"], true);
    let v = operation(&reduce(&cases[7]).unwrap(), "GET /a").unwrap();
    assert_eq!(v["truncated"], true);
    // A wrong-typed components object keeps nothing.
    assert!(reduce(&cases[3]).unwrap().components.is_empty());
    assert!(reduce(&cases[4]).unwrap().components.get("schemas").is_none());
}
