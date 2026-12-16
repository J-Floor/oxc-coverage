//! `merge_script_functions` against `@bcoe/v8-coverage` 1.0.2
//! `mergeScriptCovs`, applied pairwise the way `@vitest/coverage-v8` adds up
//! the coverage of one module across test files. Inputs are real V8 precise
//! coverage of one script run with different arguments.

use std::path::Path;

use oxc_coverage_v8::{V8FunctionCoverage, merge_script_functions};
use serde_json::Value;

#[test]
fn matches_bcoe_merge_script_covs() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/merge");
    let mut count = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let fixture: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let inputs: Vec<Vec<V8FunctionCoverage>> =
            serde_json::from_value(fixture["inputs"].clone()).unwrap();
        let mut merged: Option<Vec<V8FunctionCoverage>> = None;
        for input in &inputs {
            merged = Some(match &merged {
                None => merge_script_functions(&[input]),
                Some(previous) => merge_script_functions(&[previous, input]),
            });
        }
        assert_eq!(
            serde_json::to_value(merged.unwrap()).unwrap(),
            fixture["expected"],
            "{}",
            path.display()
        );
        count += 1;
    }
    assert_eq!(count, 3);
}
