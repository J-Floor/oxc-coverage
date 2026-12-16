//! `trace::TraceMap` against `@jridgewell/trace-mapping` 0.3.31: every
//! `originalPositionFor` (both biases, `Infinity` columns),
//! `allGeneratedPositionsFor` and `sourceContentFor` result of two maps with
//! tied columns, sourceless segments, unsorted lines and `..` sources.

use std::path::Path;

use oxc_coverage_source_maps::trace::{Column, TraceBias, TraceMap};
use serde_json::{Value, json};

#[test]
fn matches_trace_mapping() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/trace");
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let fixture: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let map = TraceMap::from_value(&fixture["map"]).unwrap();
        assert_eq!(json!(map.resolved_sources()), fixture["resolvedSources"]);
        for query in fixture["queries"].as_array().unwrap() {
            let actual = match query["kind"].as_str().unwrap() {
                "original" => {
                    let column = match &query["column"] {
                        Value::String(_) => Column::Infinity,
                        number => Column::At(u32::try_from(number.as_u64().unwrap()).unwrap()),
                    };
                    let bias = if query["bias"] == "glb" {
                        TraceBias::GreatestLowerBound
                    } else {
                        TraceBias::LeastUpperBound
                    };
                    let line = u32::try_from(query["line"].as_u64().unwrap()).unwrap();
                    match map.original_position_for(line, column, bias) {
                        Some(found) => json!({
                            "source": map.resolved_sources()[found.source as usize],
                            "line": found.line,
                            "column": found.column,
                        }),
                        None => Value::Null,
                    }
                }
                "generated" => {
                    let positions = map.all_generated_positions_for(
                        query["source"].as_str().unwrap(),
                        u32::try_from(query["line"].as_u64().unwrap()).unwrap(),
                        u32::try_from(query["column"].as_u64().unwrap()).unwrap(),
                    );
                    json!(
                        positions
                            .iter()
                            .map(|p| json!({"line": p.line, "column": p.column}))
                            .collect::<Vec<_>>()
                    )
                }
                _ => json!(map.source_content_for(query["source"].as_str().unwrap())),
            };
            assert_eq!(actual, query["expected"], "{} {query}", path.display());
        }
    }
}

#[test]
fn malformed_maps_are_errors() {
    for json in [
        r#"{"version":3,"sources":["a"],"mappings":"A$"}"#,
        r#"{"version":3,"sources":["a"],"mappings":"AA"}"#,
        r#"{"version":3,"sources":["a"],"mappings":"AAAA,ACAA"}"#,
        r#"{"version":3,"sources":["a"],"mappings":"g"}"#,
        r#"{"version":3,"sources":["a"]}"#,
        r#"{"version":3,"mappings":""}"#,
        r#"{"sections":[]}"#,
        "[]",
        "not json",
    ] {
        assert!(TraceMap::from_json(json).is_err(), "{json}");
    }
}
