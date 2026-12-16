//! istanbul-reports `lcovonly` records.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use oxc_coverage_report::{NodeKind, ReportNode};
use oxc_coverage_types::FileCoverage;
use oxc_coverage_types::merge::ordered_ids;

use super::source_path;

struct Collect<'a> {
    files: Vec<(&'a ReportNode, &'a FileCoverage)>,
}

impl<'a> Collect<'a> {
    fn visit(&mut self, node: &'a ReportNode) {
        match &node.kind {
            NodeKind::File { coverage } => self.files.push((node, coverage)),
            NodeKind::Folder { children } => children.iter().for_each(|child| self.visit(child)),
        }
    }
}

/// JavaScript string order (UTF-16 code units).
fn js_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn parent_dir(path: &str) -> &str {
    path.rfind('/').map_or("", |index| &path[..index])
}

/// Every file of the report in `pkg` summarizer order.
pub fn write_report<W: io::Write>(
    root: &ReportNode,
    root_dir: &Path,
    out: &mut W,
) -> io::Result<()> {
    let mut collect = Collect { files: Vec::new() };
    collect.visit(root);
    let mut files = collect.files;
    files.sort_by(|(_, a), (_, b)| {
        js_cmp(parent_dir(&a.path), parent_dir(&b.path)).then_with(|| js_cmp(&a.path, &b.path))
    });
    for (node, coverage) in files {
        let sf = source_path(coverage, node, root_dir);
        write_file_record(out, coverage, &sf)?;
    }
    Ok(())
}

/// `FileCoverage.getLineCoverage`: per start line, the highest statement count.
fn line_coverage(file: &FileCoverage) -> BTreeMap<u32, u32> {
    let mut lines = BTreeMap::new();
    for id in ordered_ids(&file.s) {
        let Some(loc) = file.statement_map.get(id) else { continue };
        let hits = file.s[id];
        lines
            .entry(loc.start.line)
            .and_modify(|best: &mut u32| *best = (*best).max(hits))
            .or_insert(hits);
    }
    lines
}

pub fn write_file_record<W: io::Write>(
    out: &mut W,
    file: &FileCoverage,
    sf: &str,
) -> io::Result<()> {
    writeln!(out, "TN:")?;
    writeln!(out, "SF:{sf}")?;
    let fn_ids = ordered_ids(&file.fn_map);
    for id in &fn_ids {
        writeln!(out, "FN:{},{}", file.fn_map[*id].decl.start.line, file.fn_map[*id].name)?;
    }
    writeln!(out, "FNF:{}", file.f.len())?;
    writeln!(out, "FNH:{}", file.f.values().filter(|&&hits| hits > 0).count())?;
    for id in &fn_ids {
        match file.f.get(*id) {
            Some(hits) => writeln!(out, "FNDA:{hits},{}", file.fn_map[*id].name)?,
            None => writeln!(out, "FNDA:,{}", file.fn_map[*id].name)?,
        }
    }
    let lines = line_coverage(file);
    for (line, hits) in &lines {
        writeln!(out, "DA:{line},{hits}")?;
    }
    writeln!(out, "LF:{}", lines.len())?;
    writeln!(out, "LH:{}", lines.values().filter(|&&hits| hits > 0).count())?;
    let mut total = 0usize;
    let mut covered = 0usize;
    for id in ordered_ids(&file.b) {
        let arms = &file.b[id];
        total += arms.len();
        covered += arms.iter().filter(|&&hits| hits > 0).count();
        let Some(entry) = file.branch_map.get(id) else { continue };
        for (index, hits) in arms.iter().enumerate() {
            writeln!(out, "BRDA:{},{id},{index},{hits}", entry.loc.start.line)?;
        }
    }
    writeln!(out, "BRF:{total}")?;
    writeln!(out, "BRH:{covered}")?;
    writeln!(out, "end_of_record")
}
