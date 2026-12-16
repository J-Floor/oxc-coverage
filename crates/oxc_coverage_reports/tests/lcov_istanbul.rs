//! The `Istanbul` LCOV dialect against `@vitest/istanbul-lib-report` 2.1.1
//! `lcovonly` (the reporter `@vitest/coverage-v8` writes `lcov.info` with),
//! including its `pkg` summarizer file order over nested directories.

use std::path::Path;

use oxc_coverage_report::summarize;
use oxc_coverage_reports::lcov::{LcovDialect, write_dialect};
use oxc_coverage_types::CoverageMap;
use serde_json::Value;

#[test]
fn matches_istanbul_lcovonly_byte_for_byte() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lcov/istanbul.json");
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let map: CoverageMap = serde_json::from_value(fixture["map"].clone()).unwrap();
    let mut out = Vec::new();
    write_dialect(
        &summarize(&map),
        Path::new(fixture["root"].as_str().unwrap()),
        LcovDialect::Istanbul,
        &mut out,
    )
    .unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), fixture["lcov"].as_str().unwrap());
}
