//! `ast_v8` against `ast-v8-to-istanbul` 1.0.8 as `@vitest/coverage-v8` 5.1.2
//! calls it. The fixtures under `tests/fixtures/ast_v8/` hold real V8 precise
//! coverage of each snippet run behind Vite's module-runner wrapper, and the
//! JavaScript converter's output for it (with Vitest's `ignoreNode` rules).

use std::path::Path;

use oxc_coverage_instrument::ast_v8::{
    IgnoreNodes, MappedError, MappedOptions, V8Script, v8_to_istanbul_mapped,
};
use oxc_coverage_instrument::{V8CoverageRange, V8FunctionCoverage};
use oxc_coverage_types::CoverageMap;
use serde_json::Value;

fn vitest() -> MappedOptions {
    MappedOptions { ignore_nodes: IgnoreNodes::Vitest, ignore_class_methods: Vec::new() }
}

fn no_files(_: &str) -> Option<String> {
    None
}

fn run_fixture(path: &Path) {
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let functions: Vec<V8FunctionCoverage> =
        serde_json::from_value(fixture["functions"].clone()).unwrap();
    let map = (!fixture["map"].is_null()).then(|| fixture["map"].to_string());
    let script = V8Script {
        url: fixture["url"].as_str().unwrap(),
        code: fixture["code"].as_str().unwrap(),
        source_map: map.as_deref(),
        functions: &functions,
        wrapper_length: u32::try_from(fixture["wrapperLength"].as_u64().unwrap()).unwrap(),
    };
    let actual = v8_to_istanbul_mapped(&script, &vitest(), &no_files).unwrap();
    let expected: CoverageMap = serde_json::from_value(fixture["expected"].clone()).unwrap();
    assert_eq!(
        serde_json::to_value(&actual).unwrap(),
        serde_json::to_value(&expected).unwrap(),
        "fixture {}",
        path.display()
    );
}

#[test]
fn matches_ast_v8_to_istanbul_fixtures() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ast_v8");
    let mut count = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "json") {
            run_fixture(&path);
            count += 1;
        }
    }
    assert!(count >= 9, "expected the fixture corpus, found {count}");
}

fn whole(code: &str) -> Vec<V8FunctionCoverage> {
    let end = u32::try_from(code.encode_utf16().count()).unwrap();
    vec![V8FunctionCoverage {
        function_name: String::new(),
        ranges: vec![V8CoverageRange { start_offset: 0, end_offset: end, count: 1 }],
        is_block_coverage: true,
    }]
}

fn convert(
    code: &str,
    map: Option<&str>,
    loader: &dyn Fn(&str) -> Option<String>,
) -> Result<CoverageMap, MappedError> {
    let functions = whole(code);
    let script = V8Script {
        url: "file:///project/src/a.js",
        code,
        source_map: map,
        functions: &functions,
        wrapper_length: 0,
    };
    v8_to_istanbul_mapped(&script, &vitest(), loader)
}

#[test]
fn malformed_source_map_is_an_error() {
    let error = convert(
        "const a = 1;\n",
        Some(r#"{"version":3,"sources":["a.ts"],"mappings":"!!"}"#),
        &no_files,
    )
    .unwrap_err();
    assert!(matches!(error, MappedError::SourceMap { .. }), "{error:?}");
}

#[test]
fn source_map_pointing_at_a_missing_source_is_an_error() {
    let error = convert(
        "const a = 1;\n",
        Some(r#"{"version":3,"sources":["a.ts"],"mappings":"AAAA,CCAA"}"#),
        &no_files,
    )
    .unwrap_err();
    assert!(matches!(error, MappedError::SourceMap { .. }), "{error:?}");
}

#[test]
fn unreadable_external_source_map_is_an_error() {
    let error =
        convert("const a = 1;\n//# sourceMappingURL=a.js.map\n", None, &no_files).unwrap_err();
    assert!(matches!(error, MappedError::SourceMap { .. }), "{error:?}");
}

#[test]
fn undecodable_inline_source_map_is_an_error() {
    let error = convert(
        "const a = 1;\n//# sourceMappingURL=data:application/json;base64,!!!\n",
        None,
        &no_files,
    )
    .unwrap_err();
    assert!(matches!(error, MappedError::SourceMap { .. }), "{error:?}");
}

#[test]
fn external_source_map_is_read_through_the_loader() {
    let map = r#"{"version":3,"sources":["a.ts"],"sourcesContent":["const a = 1;"],"mappings":"AAAA,MAAM,EAAE,GAAG"}"#;
    let loader = |path: &str| (path == "/project/src/a.js.map").then(|| map.to_owned());
    let coverage = convert("const a = 1;\n//# sourceMappingURL=a.js.map\n", None, &loader).unwrap();
    assert!(coverage.contains_key("/project/src/a.ts"), "{:?}", coverage.keys());
}

#[test]
fn code_that_does_not_parse_is_an_error() {
    let error = convert("const = ;\n", None, &no_files).unwrap_err();
    assert!(matches!(error, MappedError::Parse { .. }), "{error:?}");
}

#[test]
fn utf16_positions_after_astral_characters() {
    // "😀" is two UTF-16 code units, so the second initializer starts at column 26.
    let code = "const s = \"😀\"; const t = 1;\n";
    let coverage = convert(code, None, &no_files).unwrap();
    let file = &coverage["/project/src/a.js"];
    let columns: Vec<u32> = file.statement_map.values().map(|loc| loc.start.column).collect();
    assert_eq!(columns, vec![10, 26]);
}
