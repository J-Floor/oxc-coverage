//! Node offsets to original locations (`Locator` of `ast-v8-to-istanbul`).

use oxc_coverage_source_maps::trace::{Column, TraceBias, TraceMap};
use oxc_coverage_types::UNKNOWN_COLUMN;
use rustc_hash::{FxHashMap, FxHashSet};

use super::hints::ignored_lines;

/// An original position; `source` indexes the map's sources.
#[derive(Debug, Clone)]
pub struct MappedPosition {
    pub line: u32,
    /// [`UNKNOWN_COLUMN`] for `Infinity`.
    pub column: u32,
    pub source: u32,
}

#[derive(Debug, Clone)]
pub struct MappedLoc {
    pub start: MappedPosition,
    pub end: MappedPosition,
}

pub struct Locator<'a> {
    line_starts: Vec<u32>,
    map: &'a TraceMap,
    ignored: FxHashMap<u32, FxHashSet<u32>>,
    read_source: &'a dyn Fn(&str) -> Option<String>,
}

impl<'a> Locator<'a> {
    pub fn new(
        code: &str,
        map: &'a TraceMap,
        read_source: &'a dyn Fn(&str) -> Option<String>,
    ) -> Self {
        let mut line_starts = vec![0u32];
        let mut offset = 0u32;
        for c in code.chars() {
            offset += u32::try_from(c.len_utf16()).unwrap_or(2);
            if c == '\n' {
                line_starts.push(offset);
            }
        }
        Self { line_starts, map, ignored: FxHashMap::default(), read_source }
    }

    /// `offsetToNeedle`: 1-based line, 0-based column (may be -1 for an end
    /// offset at a line start).
    fn needle(&self, offset: u32) -> (u32, i64) {
        let index = self.line_starts.partition_point(|&start| start <= offset) - 1;
        let line = u32::try_from(index + 1).unwrap_or(u32::MAX);
        (line, i64::from(offset) - i64::from(self.line_starts[index]))
    }

    /// `getPosition`: greatest lower bound, then least upper bound.
    fn position(&self, line: u32, column: Column) -> Option<MappedPosition> {
        let traced = self
            .map
            .original_position_for(line, column, TraceBias::GreatestLowerBound)
            .or_else(|| self.map.original_position_for(line, column, TraceBias::LeastUpperBound))?;
        Some(MappedPosition { line: traced.line, column: traced.column, source: traced.source })
    }

    /// `getLoc`: `Ok(None)` when the node does not map or lies on an ignored
    /// line.
    pub fn loc(&mut self, start: u32, end: u32) -> Result<Option<MappedLoc>, String> {
        let (start_line, start_column) = self.needle(start);
        let start_column = u32::try_from(start_column).unwrap_or(0);
        let Some(mapped_start) = self.position(start_line, Column::At(start_column)) else {
            return Ok(None);
        };
        let (end_line, end_column) = self.needle(end);
        let end_column = end_column - 1;
        let end_column = u32::try_from(end_column).map_err(|_| {
            "`column` must be greater than or equal to 0 (columns start at column 0)".to_owned()
        })?;
        let mut mapped_end = self.position(end_line, Column::At(end_column));
        if mapped_end.is_none() {
            let mut line = end_line;
            while line >= start_line && mapped_end.is_none() {
                mapped_end = self.position(line, Column::Infinity);
                if line == 0 {
                    break;
                }
                line -= 1;
            }
        }
        let Some(mut mapped_end) = mapped_end else { return Ok(None) };
        self.widen_end(&mut mapped_end);
        if self.is_ignored(&mapped_start) {
            return Ok(None);
        }
        Ok(Some(MappedLoc { start: mapped_start, end: mapped_end }))
    }

    /// Moves the end to the start of the next original segment on the same
    /// line, or to `Infinity` when nothing maps past it.
    fn widen_end(&self, end: &mut MappedPosition) {
        let source = &self.map.resolved_sources()[end.source as usize];
        let generated = self.map.all_generated_positions_for(source, end.line, end.column + 1);
        if generated.is_empty() {
            end.column = UNKNOWN_COLUMN;
            return;
        }
        for position in generated {
            let Some(traced) = self.map.original_position_for(
                position.line,
                Column::At(position.column),
                TraceBias::GreatestLowerBound,
            ) else {
                continue;
            };
            if traced.line == end.line {
                *end = MappedPosition {
                    line: traced.line,
                    column: traced.column,
                    source: traced.source,
                };
                break;
            }
        }
    }

    fn is_ignored(&mut self, start: &MappedPosition) -> bool {
        let map = self.map;
        let read_source = self.read_source;
        let lines = self.ignored.entry(start.source).or_insert_with(|| {
            let source = &map.resolved_sources()[start.source as usize];
            match map.source_content_for(source) {
                Some(content) => ignored_lines(Some(content)),
                None => ignored_lines(read_source(source).as_deref()),
            }
        });
        lines.contains(&start.line)
    }
}
