//! V8 coverage to source-mapped Istanbul coverage with the semantics of
//! `ast-v8-to-istanbul` 1.0, the converter `@vitest/coverage-v8` 5.1 uses.
//!
//! The input is what V8 ran: the transformed module code (without the
//! runner's wrapper), its source map, the V8 function coverage of the script
//! and the wrapper length in UTF-16 code units. Every statement, function and
//! branch node is mapped through the source map on its own (nodes that do not
//! map are left out), its count is the count of the innermost V8 range at
//! its start, and the result is one [`FileCoverage`] per original source.
//!
//! Unlike the JavaScript converter, a source map that cannot be read, a
//! referenced map that cannot be loaded and code that does not parse are
//! errors, never an empty or identity mapping.

mod estree;
mod hints;
mod locator;
mod ranges;
pub mod url;
mod vitest;

use std::collections::BTreeMap;
use std::fmt;

use oxc_coverage_source_maps::trace::TraceMap;
use oxc_coverage_types::{BranchEntry, CoverageMap, FileCoverage, FnEntry, Location, Position};
use oxc_coverage_v8::V8FunctionCoverage;
use rustc_hash::{FxHashMap, FxHashSet};

use self::estree::Value;
use self::hints::{Hint, HintKind, hint_at, ignore_hints};
use self::locator::{Locator, MappedLoc, MappedPosition};
use self::ranges::Counts;

/// Which nodes a coverage producer marks as not being user code.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IgnoreNodes {
    /// Keep every node.
    #[default]
    None,
    /// The rules of `@vitest/coverage-v8` 5.1 (Vite SSR helpers, CommonJS
    /// interop, `import.meta.vitest` blocks, `import.meta.env` assignments,
    /// SWC decorators).
    Vitest,
}

/// Options of [`v8_to_istanbul_mapped`].
#[derive(Debug, Clone, Default)]
pub struct MappedOptions {
    /// Node rules for the producer of the code.
    pub ignore_nodes: IgnoreNodes,
    /// Class method names to leave out (`coverage.ignoreClassMethods`).
    pub ignore_class_methods: Vec<String>,
}

/// One script as V8 ran it.
#[derive(Debug, Clone, Copy)]
pub struct V8Script<'a> {
    /// The module's `file://` URL.
    pub url: &'a str,
    /// The code V8 ran, without the runner's wrapper.
    pub code: &'a str,
    /// The source map of `code` as JSON, if the producer has one. Without
    /// it, an inline or external `sourceMappingURL` of `code` is used, and
    /// without that the code maps onto itself.
    pub source_map: Option<&'a str>,
    /// V8 function coverage of the script (empty for a file that never ran).
    pub functions: &'a [V8FunctionCoverage],
    /// UTF-16 length of the wrapper V8 saw before `code`.
    pub wrapper_length: u32,
}

/// Why a script could not be converted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MappedError {
    /// The code does not parse.
    Parse { url: String, message: String },
    /// The source map is malformed or a referenced map could not be loaded.
    SourceMap { url: String, message: String },
    /// A node position cannot be traced (the JavaScript converter throws).
    Location { url: String, message: String },
}

impl fmt::Display for MappedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse { url, message } => write!(f, "{url}: parse error: {message}"),
            Self::SourceMap { url, message } => write!(f, "{url}: source map: {message}"),
            Self::Location { url, message } => write!(f, "{url}: {message}"),
        }
    }
}

impl std::error::Error for MappedError {}

/// Convert the V8 coverage of one script to Istanbul coverage of its original
/// sources, keyed by absolute path.
///
/// `loader` reads an external source map (by the path the
/// `sourceMappingURL` resolves to) and an original source without
/// `sourcesContent` (by its path) when it holds `ignore start` hints.
///
/// The walk recurses once per AST level; run deeply nested inputs on a
/// thread with a large stack.
///
/// # Errors
///
/// See [`MappedError`].
pub fn v8_to_istanbul_mapped(
    script: &V8Script<'_>,
    options: &MappedOptions,
    loader: &dyn Fn(&str) -> Option<String>,
) -> Result<CoverageMap, MappedError> {
    let url = script.url;
    let filename = url::file_url_to_path(url)
        .map_err(|message| MappedError::Location { url: url.to_owned(), message })?;
    let parsed = estree::parse(script.code)
        .map_err(|message| MappedError::Parse { url: url.to_owned(), message })?;
    let hints = ignore_hints(script.code, &parsed.comments);
    if hints.first().is_some_and(|hint| hint.kind == HintKind::File) {
        return Ok(CoverageMap::new());
    }
    let map = load_map(script, &filename, loader)
        .map_err(|message| MappedError::SourceMap { url: url.to_owned(), message })?;
    let directory = url::dirname(&filename).to_owned();
    let read_source = |source: &str| -> Option<String> {
        if source.starts_with("file://") { None } else { loader(source) }
    };
    let mut files = Files::new(&map, &filename, &directory)
        .map_err(|message| MappedError::Location { url: url.to_owned(), message })?;
    let mut walker = Walker {
        hints: &hints,
        ignored: None,
        skipped: FxHashSet::default(),
        covered: FxHashSet::default(),
        options,
        mapper: Mapper {
            locator: Locator::new(script.code, &map, &read_source),
            counts: Counts::new(script.functions),
            wrapper_length: script.wrapper_length,
            files: &mut files,
            directory: &directory,
            map: &map,
        },
    };
    walker
        .visit(Node::Real(&parsed.program))
        .map_err(|message| MappedError::Location { url: url.to_owned(), message })?;
    Ok(files.finish())
}

/// `CoverageMapper.create`: the given map, else an inline or external
/// `sourceMappingURL`, else a map of the code onto itself.
fn load_map(
    script: &V8Script<'_>,
    filename: &str,
    loader: &dyn Fn(&str) -> Option<String>,
) -> Result<TraceMap, String> {
    if let Some(json) = script.source_map {
        return TraceMap::from_json(json).map_err(|error| error.to_string());
    }
    if let Some(reference) = source_mapping_url(script.code) {
        const DATA: &str = "data:application/json;base64,";
        let json = if let Some(index) = reference.rfind(DATA) {
            let decoded = base64_decode(&reference[index + DATA.len()..])
                .ok_or_else(|| "inline source map is not valid base64".to_owned())?;
            String::from_utf8(decoded).map_err(|_| "inline source map is not UTF-8".to_owned())?
        } else {
            let path = url::resolve(url::dirname(filename), reference);
            loader(&path).ok_or_else(|| format!("cannot load source map {path}"))?
        };
        return TraceMap::from_json(&json).map_err(|error| error.to_string());
    }
    Ok(TraceMap::identity(filename, script.code))
}

/// The first `#\s*sourceMappingURL=(.*)` of the code, to the end of its line.
fn source_mapping_url(code: &str) -> Option<&str> {
    let mut search = 0;
    while let Some(found) = code[search..].find('#') {
        let hash = search + found;
        let rest = code[hash + 1..].trim_start_matches(|c: char| c.is_whitespace() && c != '\n');
        if let Some(value) = rest.strip_prefix("sourceMappingURL=") {
            let end = value.find('\n').unwrap_or(value.len());
            return Some(value[..end].trim_end_matches('\r'));
        }
        search = hash + 1;
    }
    None
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in text.trim().bytes() {
        if byte == b'=' {
            break;
        }
        let digit = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(digit);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((buffer >> bits) & 0xff).unwrap_or_default());
        }
    }
    Some(out)
}

/// A walked node: an ESTree node, or the `BlockStatement` the JavaScript
/// walker wraps around a non-block `if` arm.
#[derive(Clone, Copy)]
enum Node<'v> {
    Real(&'v Value),
    Block(&'v Value),
}

impl<'v> Node<'v> {
    fn id(self) -> usize {
        match self {
            Self::Real(value) => std::ptr::from_ref(value) as usize,
            Self::Block(value) => std::ptr::from_ref(value) as usize + 1,
        }
    }

    fn value(self) -> &'v Value {
        match self {
            Self::Real(value) | Self::Block(value) => value,
        }
    }

    fn node_type(self) -> &'v str {
        match self {
            Self::Real(value) => value.node_type().unwrap_or(""),
            Self::Block(_) => "BlockStatement",
        }
    }

    fn start(self) -> u32 {
        self.value().start()
    }

    fn end(self) -> u32 {
        self.value().end()
    }
}

/// The node kinds `ignoreNode` is asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    Statement,
    Function,
    Branch,
}

/// An `ignoreNode` answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoreDecision {
    Keep,
    Ignore,
    /// `"ignore-this-and-nested-nodes"`.
    IgnoreNested,
}

/// A span to map: a node, or the one-unit declaration span at a node start.
#[derive(Clone, Copy)]
struct Span {
    start: u32,
    end: u32,
}

impl Span {
    fn of(node: Node<'_>) -> Self {
        Self { start: node.start(), end: node.end() }
    }

    fn first_unit(node: Node<'_>) -> Self {
        Self { start: node.start(), end: node.start() + 1 }
    }
}

struct Walker<'a, 'm> {
    hints: &'a [Hint],
    ignored: Option<usize>,
    skipped: FxHashSet<usize>,
    covered: FxHashSet<usize>,
    options: &'a MappedOptions,
    mapper: Mapper<'m>,
}

impl Walker<'_, '_> {
    fn visit(&mut self, node: Node<'_>) -> Result<(), String> {
        self.enter(node)?;
        match node {
            Node::Block(inner) => self.visit(Node::Real(inner))?,
            Node::Real(value) => self.visit_children(value)?,
        }
        if self.ignored == Some(node.id()) {
            self.ignored = None;
        }
        Ok(())
    }

    fn visit_children(&mut self, value: &Value) -> Result<(), String> {
        let Value::Object(fields) = value else { return Ok(()) };
        let node_type = value.node_type().unwrap_or("");
        for (key, child) in fields {
            match child {
                Value::Array(items) => {
                    for item in items {
                        if item.node_type().is_none()
                            || self.drops_class_member(node_type, key, item)
                        {
                            continue;
                        }
                        self.visit(Node::Real(item))?;
                    }
                }
                Value::Object(_) if child.node_type().is_some() => {
                    let wrap = node_type == "IfStatement"
                        && matches!(&**key, "consequent" | "alternate")
                        && !child.is_type("BlockStatement");
                    self.visit(if wrap { Node::Block(child) } else { Node::Real(child) })?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The `ClassBody` handler drops methods named in `ignoreClassMethods`
    /// before the walker reaches them.
    fn drops_class_member(&self, node_type: &str, key: &str, item: &Value) -> bool {
        node_type == "ClassBody"
            && key == "body"
            && !self.options.ignore_class_methods.is_empty()
            && matches!(item.node_type(), Some("MethodDefinition" | "ClassMethod"))
            && self.is_ignored_method_name(item.child("key"))
    }

    fn is_ignored_method_name(&self, key: Option<&Value>) -> bool {
        let Some(key) = key.filter(|key| key.is_type("Identifier")) else { return false };
        let name = key.get("name").and_then(Value::as_str).unwrap_or("");
        !name.is_empty() && self.options.ignore_class_methods.iter().any(|method| method == name)
    }

    fn enter(&mut self, node: Node<'_>) -> Result<(), String> {
        if self.ignored.is_some() {
            return Ok(());
        }
        if hint_at(self.hints, node.start()) == Some(HintKind::Next) {
            self.ignored = Some(node.id());
            return Ok(());
        }
        let node_type = node.node_type();
        if self.skipped.contains(&node.id()) && node_type != "LogicalExpression" {
            self.ignored = Some(node.id());
        }
        let Node::Real(value) = node else { return Ok(()) };
        self.dispatch(node_type, value)
    }

    fn dispatch(&mut self, node_type: &str, value: &Value) -> Result<(), String> {
        let node = Node::Real(value);
        match node_type {
            "FunctionDeclaration" => self.function(value, None),
            "FunctionExpression" => {
                let id_name =
                    value.child("id").and_then(|id| id.get("name")).and_then(Value::as_str);
                if id_name.is_some_and(|name| {
                    self.options.ignore_class_methods.iter().any(|method| method == name)
                }) {
                    self.ignored = Some(node.id());
                    return Ok(());
                }
                if self.covered.contains(&node.id()) {
                    return Ok(());
                }
                self.function(value, None)
            }
            "MethodDefinition" => {
                let Some(function) = value.child("value") else { return Ok(()) };
                if function.is_type("FunctionExpression") {
                    self.covered.insert(Node::Real(function).id());
                }
                let Some(body) = function.child("body") else { return Ok(()) };
                self.on_function(
                    value,
                    Span::of(Node::Real(body)),
                    Span::first_unit(node),
                    Node::Real(function),
                )
            }
            "Property" => {
                let Some(function) =
                    value.child("value").filter(|v| v.is_type("FunctionExpression"))
                else {
                    return Ok(());
                };
                self.covered.insert(Node::Real(function).id());
                let (Some(body), Some(key)) = (function.child("body"), value.child("key")) else {
                    return Ok(());
                };
                self.on_function(value, Span::of(Node::Real(body)), Span::of(Node::Real(key)), node)
            }
            "ArrowFunctionExpression" => {
                let Some(body) = value.child("body") else { return Ok(()) };
                self.on_function(value, Span::of(Node::Real(body)), Span::first_unit(node), node)?;
                if body.is_type("BlockStatement") {
                    return Ok(());
                }
                self.on_statement(Node::Real(body), Some(node))
            }
            "ExpressionStatement" => {
                let expression = value.child("expression");
                let use_strict = expression.is_some_and(|e| {
                    e.is_type("Literal")
                        && e.get("value").and_then(Value::as_str) == Some("use strict")
                });
                if use_strict { Ok(()) } else { self.on_statement(node, None) }
            }
            "BreakStatement" | "ContinueStatement" | "DebuggerStatement" | "ReturnStatement"
            | "ThrowStatement" | "TryStatement" | "ForStatement" | "ForInStatement"
            | "ForOfStatement" | "WhileStatement" | "DoWhileStatement" | "WithStatement"
            | "LabeledStatement" => self.on_statement(node, None),
            "VariableDeclarator" => match value.child("init") {
                Some(init) => self.on_statement(Node::Real(init), Some(node)),
                None => Ok(()),
            },
            "ClassBody" => self.class_body(value),
            "IfStatement" => self.if_statement(value),
            "SwitchStatement" => {
                let mut arms = Vec::new();
                if let Some(Value::Array(cases)) = value.get("cases") {
                    for case in cases {
                        if hint_at(self.hints, case.start()) != Some(HintKind::Next) {
                            arms.push(Some(Node::Real(case)));
                        }
                    }
                }
                self.on_branch("switch", node, &arms)?;
                self.on_statement(node, None)
            }
            "ConditionalExpression" => {
                let mut arms = Vec::new();
                for key in ["consequent", "alternate"] {
                    let Some(arm) = value.child(key) else { continue };
                    if hint_at(self.hints, arm.start()) == Some(HintKind::Next) {
                        self.skipped.insert(Node::Real(arm).id());
                    } else {
                        arms.push(Some(Node::Real(arm)));
                    }
                }
                self.on_branch("cond-expr", node, &arms)
            }
            "LogicalExpression" => {
                if self.skipped.contains(&node.id()) {
                    return Ok(());
                }
                let mut arms = Vec::new();
                self.flatten_logical(value, &mut arms);
                self.on_branch("binary-expr", node, &arms)
            }
            "AssignmentPattern" => match value.child("right") {
                Some(right) => self.on_branch("default-arg", node, &[Some(Node::Real(right))]),
                None => Ok(()),
            },
            _ => Ok(()),
        }
    }

    fn function(&mut self, value: &Value, count: Option<Node<'_>>) -> Result<(), String> {
        let node = Node::Real(value);
        let Some(body) = value.child("body") else { return Ok(()) };
        let decl = match value.child("id") {
            Some(id) => Span::of(Node::Real(id)),
            None => Span::first_unit(node),
        };
        self.on_function(value, Span::of(Node::Real(body)), decl, count.unwrap_or(node))
    }

    fn flatten_logical<'v>(&mut self, value: &'v Value, arms: &mut Vec<Option<Node<'v>>>) {
        if value.is_type("LogicalExpression") {
            self.skipped.insert(Node::Real(value).id());
            if hint_at(self.hints, value.start()) != Some(HintKind::Next) {
                if let Some(left) = value.child("left") {
                    self.flatten_logical(left, arms);
                }
                if let Some(right) = value.child("right") {
                    self.flatten_logical(right, arms);
                }
                return;
            }
        }
        arms.push(Some(Node::Real(value)));
    }

    fn class_body(&mut self, value: &Value) -> Result<(), String> {
        let Some(Value::Array(members)) = value.get("body") else { return Ok(()) };
        for member in members {
            if self.drops_class_member("ClassBody", "body", member) {
                continue;
            }
            let field = matches!(
                member.node_type(),
                Some("PropertyDefinition" | "ClassProperty" | "ClassPrivateProperty")
            );
            if let Some(initializer) = member.child("value").filter(|_| field) {
                self.on_statement(Node::Real(initializer), None)?;
            }
        }
        Ok(())
    }

    fn if_statement(&mut self, value: &Value) -> Result<(), String> {
        let node = Node::Real(value);
        let hint = hint_at(self.hints, value.start());
        let arm = |key: &str| {
            value.child(key).map(|arm| {
                if arm.is_type("BlockStatement") { Node::Real(arm) } else { Node::Block(arm) }
            })
        };
        let consequent = arm("consequent");
        let alternate = arm("alternate");
        let mut arms = Vec::new();
        if hint == Some(HintKind::If) {
            if let Some(consequent) = consequent {
                self.skipped.insert(consequent.id());
            }
        } else {
            arms.push(consequent);
        }
        if hint == Some(HintKind::Else) && alternate.is_some() {
            if let Some(alternate) = alternate {
                self.skipped.insert(alternate.id());
            }
        } else if hint != Some(HintKind::If) && hint != Some(HintKind::Else) {
            arms.push(alternate);
        }
        self.on_branch("if", node, &arms)?;
        self.on_statement(node, None)
    }

    /// `#t`: asks the node rules and starts ignoring the subtree when told to.
    fn ignore(&mut self, value: &Value, kind: NodeKind) -> bool {
        let decision = match self.mapper_ignore_nodes() {
            IgnoreNodes::None => IgnoreDecision::Keep,
            IgnoreNodes::Vitest => vitest::ignore_node(value, kind),
        };
        match decision {
            IgnoreDecision::Keep => false,
            IgnoreDecision::Ignore => true,
            IgnoreDecision::IgnoreNested => {
                self.ignored = Some(Node::Real(value).id());
                true
            }
        }
    }

    fn mapper_ignore_nodes(&self) -> IgnoreNodes {
        self.options.ignore_nodes
    }

    fn on_function(
        &mut self,
        value: &Value,
        loc: Span,
        decl: Span,
        count: Node<'_>,
    ) -> Result<(), String> {
        if self.ignore(value, NodeKind::Function) {
            return Ok(());
        }
        let Some(loc) = self.mapper.locator.loc(loc.start, loc.end)? else { return Ok(()) };
        let Some(decl) = self.mapper.locator.loc(decl.start, decl.end)? else { return Ok(()) };
        let hits = self.mapper.count(count.start());
        let name = function_name(value);
        self.mapper.add_function(&loc, &decl, hits, name)
    }

    fn on_statement(&mut self, node: Node<'_>, count: Option<Node<'_>>) -> Result<(), String> {
        let counted = count.unwrap_or(node);
        if self.ignore(counted.value(), NodeKind::Statement) {
            return Ok(());
        }
        let Some(loc) = self.mapper.locator.loc(node.start(), node.end())? else { return Ok(()) };
        let hits = self.mapper.count(counted.start());
        self.mapper.add_statement(&loc, hits)
    }

    fn on_branch(
        &mut self,
        kind: &str,
        node: Node<'_>,
        arms: &[Option<Node<'_>>],
    ) -> Result<(), String> {
        if self.ignore(node.value(), NodeKind::Branch) {
            return Ok(());
        }
        let Some(loc) = self.mapper.locator.loc(node.start(), node.end())? else { return Ok(()) };
        let mut locations: Vec<Option<MappedLoc>> = Vec::new();
        let mut hits: Vec<i64> = Vec::new();
        for arm in arms {
            let Some(arm) = arm else {
                locations.push(None);
                let whole = i64::from(self.mapper.count(node.start()));
                hits.push(whole - hits.last().copied().unwrap_or(0));
                continue;
            };
            if let Some(arm_loc) = self.mapper.locator.loc(arm.start(), arm.end())? {
                locations.push(Some(arm_loc));
            }
            let inset = u32::from(arm.node_type() == "BlockStatement");
            hits.push(i64::from(self.mapper.count(arm.start() + inset)));
        }
        if kind == "if" && !locations.is_empty() {
            locations[0] = Some(loc.clone());
        }
        if locations.is_empty() {
            return Ok(());
        }
        self.mapper.add_branch(kind, &loc, &locations, &hits)
    }
}

/// `getFunctionName`.
fn function_name(value: &Value) -> Option<String> {
    if value.is_type("Identifier") {
        return value.get("name").and_then(Value::as_str).map(str::to_owned);
    }
    if let Some(id) = value.child("id") {
        return function_name(id);
    }
    if let Some(key) = value.child("key") {
        return function_name(key);
    }
    None
}

struct Mapper<'m> {
    locator: Locator<'m>,
    counts: Counts,
    wrapper_length: u32,
    files: &'m mut Files,
    directory: &'m str,
    map: &'m TraceMap,
}

impl Mapper<'_> {
    fn count(&self, offset: u32) -> u32 {
        self.counts.at(offset + self.wrapper_length)
    }

    /// `#e`: the original file of a mapped location.
    fn file_of(&self, loc: &MappedLoc) -> Result<String, String> {
        let sources = self.map.resolved_sources();
        let start = &sources[loc.start.source as usize];
        let source = if start.is_empty() { &sources[loc.end.source as usize] } else { start };
        if source.is_empty() {
            return Err("Missing original filename".to_owned());
        }
        source_path(source, self.directory)
    }

    fn add_function(
        &mut self,
        loc: &MappedLoc,
        decl: &MappedLoc,
        hits: u32,
        name: Option<String>,
    ) -> Result<(), String> {
        let path = self.file_of(loc)?;
        self.files.get(&path)?.add_function(to_location(loc), to_location(decl), hits, name);
        Ok(())
    }

    fn add_statement(&mut self, loc: &MappedLoc, hits: u32) -> Result<(), String> {
        let path = self.file_of(loc)?;
        self.files.get(&path)?.add_statement(to_location(loc), hits);
        Ok(())
    }

    fn add_branch(
        &mut self,
        kind: &str,
        loc: &MappedLoc,
        locations: &[Option<MappedLoc>],
        hits: &[i64],
    ) -> Result<(), String> {
        let path = self.file_of(loc)?;
        let locations =
            locations.iter().map(|loc| loc.as_ref().map_or_else(unknown_location, to_location));
        self.files.get(&path)?.add_branch(kind, to_location(loc), locations.collect(), hits);
        Ok(())
    }
}

fn source_path(source: &str, directory: &str) -> Result<String, String> {
    if source.starts_with("file://") {
        url::file_url_to_path(source)
    } else {
        Ok(url::resolve(directory, source))
    }
}

fn to_position(position: &MappedPosition) -> Position {
    Position { line: position.line, column: position.column }
}

fn to_location(loc: &MappedLoc) -> Location {
    Location { start: to_position(&loc.start), end: to_position(&loc.end) }
}

fn unknown_location() -> Location {
    Location { start: Position { line: 0, column: 0 }, end: Position { line: 0, column: 0 } }
}

/// The coverage of one original file while the walk adds to it.
struct FileData {
    path: String,
    statements: Vec<(Location, u32)>,
    functions: Vec<(FnEntry, u64)>,
    branches: Vec<(BranchEntry, Vec<i64>)>,
    seen: FxHashMap<String, usize>,
    function_names: FxHashMap<String, u64>,
}

fn location_key(loc: &Location) -> String {
    let column = |position: &Position| -> String {
        if position.line == 0 {
            "undefined".to_owned()
        } else if position.has_unknown_column() {
            "Infinity".to_owned()
        } else {
            position.column.to_string()
        }
    };
    let line = |position: &Position| -> String {
        if position.line == 0 { "undefined".to_owned() } else { position.line.to_string() }
    };
    format!("{}:{}:{}:{}", line(&loc.start), column(&loc.start), line(&loc.end), column(&loc.end))
}

impl FileData {
    fn new(path: String) -> Self {
        Self {
            path,
            statements: Vec::new(),
            functions: Vec::new(),
            branches: Vec::new(),
            seen: FxHashMap::default(),
            function_names: FxHashMap::default(),
        }
    }

    fn add_function(&mut self, loc: Location, decl: Location, hits: u32, name: Option<String>) {
        let key = format!("f:{}", location_key(&decl));
        let index = if let Some(&index) = self.seen.get(&key) {
            index
        } else {
            let index = self.functions.len();
            self.seen.insert(key, index);
            let name = name.map(|name| self.unique_name(&name));
            let line = loc.start.line;
            let name = name.unwrap_or_else(|| format!("(anonymous_{index})"));
            self.functions.push((FnEntry { name, line, decl, loc }, 0));
            index
        };
        self.functions[index].1 += u64::from(hits);
    }

    fn unique_name(&mut self, name: &str) -> String {
        let mut count = self.function_names.get(name).copied().unwrap_or(0) + 1;
        let mut unique = if count > 1 { format!("{name}_{count}") } else { name.to_owned() };
        while self.function_names.contains_key(&unique) {
            count += 1;
            unique = format!("{name}_{count}");
        }
        self.function_names.insert(name.to_owned(), count);
        if unique != name {
            self.function_names.insert(unique.clone(), 0);
        }
        unique
    }

    fn add_statement(&mut self, loc: Location, hits: u32) {
        let key = format!("s:{}", location_key(&loc));
        if let Some(&index) = self.seen.get(&key) {
            self.statements[index].1 = hits;
        } else {
            self.seen.insert(key, self.statements.len());
            self.statements.push((loc, hits));
        }
    }

    fn add_branch(&mut self, kind: &str, loc: Location, locations: Vec<Location>, hits: &[i64]) {
        let mut key = "b".to_owned();
        for location in &locations {
            key.push(':');
            key.push_str(&location_key(location));
        }
        let index = if let Some(&index) = self.seen.get(&key) {
            index
        } else {
            let index = self.branches.len();
            self.seen.insert(key, index);
            let arms = locations.len();
            let line = loc.start.line;
            self.branches.push((
                BranchEntry { loc, line, branch_type: kind.to_owned(), locations },
                vec![0; arms],
            ));
            index
        };
        let counts = &mut self.branches[index].1;
        for (slot, hits) in counts.iter_mut().zip(hits) {
            *slot += hits;
        }
    }

    fn finish(self) -> FileCoverage {
        let ids = |index: usize| index.to_string();
        FileCoverage {
            path: self.path,
            statement_map: self
                .statements
                .iter()
                .enumerate()
                .map(|(i, (loc, _))| (ids(i), loc.clone()))
                .collect(),
            s: self.statements.iter().enumerate().map(|(i, (_, hits))| (ids(i), *hits)).collect(),
            fn_map: self
                .functions
                .iter()
                .enumerate()
                .map(|(i, (entry, _))| (ids(i), entry.clone()))
                .collect(),
            f: self
                .functions
                .iter()
                .enumerate()
                .map(|(i, (_, hits))| (ids(i), u32::try_from(*hits).unwrap_or(u32::MAX)))
                .collect(),
            branch_map: self
                .branches
                .iter()
                .enumerate()
                .map(|(i, (entry, _))| (ids(i), entry.clone()))
                .collect(),
            // A negative arm count (an `if` without `else` whose consequent
            // ran more often than the `if`) is clamped to 0.
            b: self
                .branches
                .iter()
                .enumerate()
                .map(|(i, (_, hits))| {
                    (
                        ids(i),
                        hits.iter().map(|&h| u32::try_from(h.max(0)).unwrap_or(u32::MAX)).collect(),
                    )
                })
                .collect(),
            b_t: None,
            input_source_map: None,
            x_fallow_function_map: None,
        }
    }
}

/// The per-source files of one script (`createCoverageMapData`).
struct Files {
    files: Vec<FileData>,
    index: FxHashMap<String, usize>,
}

impl Files {
    fn new(map: &TraceMap, filename: &str, directory: &str) -> Result<Self, String> {
        let mut files = Self { files: Vec::new(), index: FxHashMap::default() };
        for source in map.sources() {
            let path = match source.as_deref() {
                Some(source) if !source.is_empty() => source_path(source, directory)?,
                _ => filename.to_owned(),
            };
            if let Some(&slot) = files.index.get(&path) {
                files.files[slot] = FileData::new(path);
            } else {
                files.index.insert(path.clone(), files.files.len());
                files.files.push(FileData::new(path));
            }
        }
        Ok(files)
    }

    fn get(&mut self, path: &str) -> Result<&mut FileData, String> {
        let slot = *self
            .index
            .get(path)
            .ok_or_else(|| format!("mapped file {path} is not one of the map's sources"))?;
        Ok(&mut self.files[slot])
    }

    fn finish(self) -> CoverageMap {
        let mut map = BTreeMap::new();
        for file in self.files {
            map.insert(file.path.clone(), file.finish());
        }
        map
    }
}
