//! Filter words for the Connections section (`env:`, `project:`, `state:`).

use ferrum_connections::filter::{Filter, StateWord};
use ferrum_connections::model::{FieldInfo, Instance, LastTest, Reference, Template};

fn template(name: &str, description: &str) -> Template {
    serde_json::from_value(serde_json::json!({
        "name": name,
        "description": description,
        "base_url": "https://example.com",
        "has_projects": true,
        "environments": [{"name": "prod"}, {"name": "test"}],
        "auth": {"scheme": "basic", "username": "public_key", "password": "secret_key"}
    }))
    .unwrap()
}

fn instance(r: &str, label: Option<&str>) -> Instance {
    let mut i = Instance::new(&Reference::parse(r).unwrap());
    i.label = label.map(str::to_string);
    i
}

fn set(i: &mut Instance, field: &str) {
    i.fields_set.insert(field.to_string(), FieldInfo { len: 8, changed: "2025-01-01".into() });
}

fn test_result(ok: bool) -> LastTest {
    LastTest { at: "2025-01-01T00:00:00Z".into(), status: Some(if ok { 200 } else { 401 }), ms: Some(5), ok, error: None }
}

#[test]
fn words_are_parsed() {
    let f = Filter::parse("Catalog env:prod state:ERROR x:y");
    assert_eq!(
        f,
        Filter { terms: vec!["catalog".into(), "x:y".into()], env: vec!["prod".into()], project: vec![], state: vec![StateWord::Error] }
    );
    let g = Filter::parse("  project:Delta   state:nokeys state:off ");
    assert_eq!(g.project, vec!["delta"]);
    assert_eq!(g.state, vec![StateWord::NoKeys, StateWord::Off]);
    assert!(g.terms.is_empty());
    assert_eq!(Filter::parse("state:weird").terms, vec!["state:weird"]);
}

#[test]
fn a_term_matches_template_project_label_environment_or_description() {
    let t = template("catalogs", "Planning portal");
    let mut i = instance("catalogs/delta/prod", Some("Delta Catalog"));
    set(&mut i, "public_key");
    set(&mut i, "secret_key");
    for term in ["counc", "bren", "ROD", "planning", "portal"] {
        assert!(Filter::parse(term).matches(&t, &i, true), "{term}");
    }
    assert!(!Filter::parse("zzz").matches(&t, &i, true));
    // A project's label counts too.
    assert!(Filter::parse("catalog").matches(&template("other", ""), &i, true));
}

#[test]
fn env_and_project_are_exact() {
    let t = template("catalogs", "");
    let i = instance("catalogs/delta/prod", None);
    assert!(Filter::parse("env:prod").matches(&t, &i, true));
    assert!(!Filter::parse("env:pro").matches(&t, &i, true));
    assert!(Filter::parse("project:delta").matches(&t, &i, true));
    assert!(!Filter::parse("project:bre").matches(&t, &i, true));
    let no_project = instance("catalogs/prod", None);
    assert!(!Filter::parse("project:delta").matches(&t, &no_project, true));
}

#[test]
fn state_words() {
    let t = template("catalogs", "");
    let mut i = instance("catalogs/delta/prod", None);
    // No keys, never tested.
    assert!(Filter::parse("state:nokeys").matches(&t, &i, true));
    assert!(!Filter::parse("state:error").matches(&t, &i, true));
    set(&mut i, "public_key");
    assert!(Filter::parse("state:nokeys").matches(&t, &i, true));
    set(&mut i, "secret_key");
    assert!(!Filter::parse("state:nokeys").matches(&t, &i, true));
    i.last_test = Some(test_result(true));
    assert!(!Filter::parse("state:error").matches(&t, &i, true));
    i.last_test = Some(test_result(false));
    assert!(Filter::parse("state:error").matches(&t, &i, true));
    assert!(!Filter::parse("state:off").matches(&t, &i, true));
    assert!(Filter::parse("state:off").matches(&t, &i, false));
    // A template without instances.
    assert!(Filter::parse("state:off").matches_template(&t, false));
    assert!(!Filter::parse("state:off").matches_template(&t, true));
    assert!(!Filter::parse("state:error").matches_template(&t, true));
}

#[test]
fn every_word_must_hold() {
    let catalogs = template("catalogs", "");
    let a = instance("catalogs/catalog/prod", None);
    let b = instance("catalogs/catalog/test", None);
    let f = Filter::parse("catalog env:prod");
    assert!(f.matches(&catalogs, &a, true));
    assert!(!f.matches(&catalogs, &b, true));
    assert!(!Filter::parse("catalog env:prod state:off").matches(&catalogs, &a, true));
    // matches_template: terms only; env:/project: exclude.
    assert!(Filter::parse("catalog").matches_template(&catalogs, true));
    assert!(!Filter::parse("catalog env:prod").matches_template(&catalogs, true));
    assert!(!Filter::parse("project:x").matches_template(&catalogs, true));
}

#[test]
fn an_empty_filter_matches_everything() {
    let t = template("catalogs", "");
    let i = instance("catalogs/delta/prod", None);
    let f = Filter::parse("   ");
    assert!(f.is_empty());
    assert!(f.matches(&t, &i, false));
    assert!(f.matches_template(&t, false));
    assert!(!Filter::parse("a").is_empty());
}
