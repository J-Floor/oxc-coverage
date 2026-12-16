//! `merge_coverage_map` against `@vitest/istanbul-lib-coverage` 2.1.1
//! (`createCoverageMap().merge(a); merge(b)`), with the inputs both in-process
//! (`Infinity` end columns) and read back from JSON (`null`).

use std::path::Path;

use oxc_coverage_types::{CoverageMap, UnknownColumns, merge_coverage_map};
use serde_json::Value;

#[test]
fn matches_istanbul_lib_coverage() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/merge");
    let mut count = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let fixture: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let flavor = match fixture["flavor"].as_str().unwrap() {
            "infinity" => UnknownColumns::Infinity,
            _ => UnknownColumns::Null,
        };
        let a: CoverageMap = serde_json::from_value(fixture["a"].clone()).unwrap();
        let b: CoverageMap = serde_json::from_value(fixture["b"].clone()).unwrap();
        let expected: CoverageMap = serde_json::from_value(fixture["expected"].clone()).unwrap();
        let mut merged = CoverageMap::new();
        merge_coverage_map(&mut merged, &a, flavor);
        merge_coverage_map(&mut merged, &b, flavor);
        assert_eq!(
            serde_json::to_value(&merged).unwrap(),
            serde_json::to_value(&expected).unwrap(),
            "{}",
            path.display()
        );
        count += 1;
    }
    assert_eq!(count, 10);
}

#[test]
fn unknown_column_survives_json() {
    let json = r#"{"start":{"line":3,"column":4},"end":{"line":5,"column":null}}"#;
    let loc: oxc_coverage_types::Location = serde_json::from_str(json).unwrap();
    assert!(loc.end.has_unknown_column());
    assert_eq!(serde_json::to_string(&loc).unwrap(), json);
}
