//! Flattened V8 block counts (`normalize` / `getCount` of `ast-v8-to-istanbul`).

use oxc_coverage_v8::V8FunctionCoverage;

/// A maximal run of code units with one count; `end` is inclusive.
#[derive(Debug, Clone, Copy)]
struct Run {
    start: u32,
    end: u32,
    count: u32,
}

/// Counts per code unit: the most specific (smallest) V8 range wins; equal
/// sizes go to the range that ends later, then to the range listed later.
pub struct Counts {
    runs: Vec<Run>,
}

impl Counts {
    pub fn new(functions: &[V8FunctionCoverage]) -> Self {
        if functions.is_empty() {
            return Self { runs: Vec::new() };
        }
        struct Range {
            start: u32,
            end: u32,
            count: u32,
            order: usize,
        }
        let mut ranges: Vec<Range> = functions
            .iter()
            .flat_map(|function| function.ranges.iter())
            .enumerate()
            .map(|(order, range)| Range {
                start: range.start_offset,
                end: range.end_offset,
                count: range.count,
                order,
            })
            .collect();
        let max_end = ranges.iter().map(|range| range.end).max().unwrap_or(0);
        // Painting larger ranges first and smaller ones on top is the hits-array
        // variant; it equals the event-sweep variant the JavaScript uses for
        // very large files.
        ranges.sort_by(|a, b| {
            let area_a = i64::from(a.end) - i64::from(a.start);
            let area_b = i64::from(b.end) - i64::from(b.start);
            area_b.cmp(&area_a).then(a.end.cmp(&b.end)).then(a.order.cmp(&b.order))
        });
        let mut hits = vec![0u32; max_end as usize];
        for range in &ranges {
            if range.start < range.end {
                hits[range.start as usize..range.end as usize].fill(range.count);
            }
        }
        let mut runs = Vec::new();
        let mut run_start = 0usize;
        for index in 1..=hits.len() {
            if index == hits.len() || hits[index] != hits[run_start] {
                runs.push(Run {
                    start: u32::try_from(run_start).unwrap_or(u32::MAX),
                    end: u32::try_from(index - 1).unwrap_or(u32::MAX),
                    count: hits[run_start],
                });
                run_start = index;
            }
        }
        Self { runs }
    }

    /// The count at `offset` (0 outside every range).
    pub fn at(&self, offset: u32) -> u32 {
        let index = self.runs.partition_point(|run| run.end < offset);
        match self.runs.get(index) {
            Some(run) if run.start <= offset && offset <= run.end => run.count,
            _ => 0,
        }
    }
}
