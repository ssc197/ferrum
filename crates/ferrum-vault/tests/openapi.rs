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
            json!({"$ref": refs[g.below(5) as usize]})
        }
        4 | 5 => Value::Array((0..g.below(4)).map(|_| random_value(g, depth + 1)).collect()),
        _ => {
            let keys = ["description", "summary", "properties", "items", "p", "$ref", "content", "schema"];
            Value::Object((0..g.below(5)).map(|_| (keys[g.below(8) as usize].to_string(), random_value(g, depth + 1))).collect())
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
            "components": {"schemas": {"A": random_value(&mut g, 0), "B": {"$ref": "#/components/schemas/A", "x": random_value(&mut g, 0)}}}});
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
    let p = path(dir.path(), "loremapi");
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
fn path_never_leaves_the_vault_directory() {
    let dir = tempfile::tempdir().unwrap();
    for bad in ["../x", "../../etc/passwd", "a/b", "a\\b", "", "Upper", "x.json/..", "..", &"a".repeat(33)] {
        let p = path(dir.path(), bad);
        assert_eq!(p.parent().unwrap(), dir.path().join("openapi"), "{bad}");
        assert!(!p.to_string_lossy().contains(".."), "{bad}");
        assert_ne!(p.file_name().unwrap().to_string_lossy(), format!("{bad}.json"));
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
