//! An ESTree view of the code V8 ran, with UTF-16 offsets.
//!
//! `ast-v8-to-istanbul` walks an ESTree AST (Rollup's parser in Vitest) in
//! object-key order. Oxc's ESTree serializer emits the same node shapes and
//! field order as acorn, so the converter parses with Oxc, converts every span
//! to UTF-16 code units, serializes to ESTree JSON, and walks that tree. This
//! keeps the node shapes the JavaScript converter sees (`AssignmentPattern`
//! for parameter defaults, `Property` for object methods, directives as
//! `ExpressionStatement`s, ...) without a hand-written AST adapter.

use std::fmt;

use oxc_allocator::Allocator;
use oxc_ast_visit::utf8_to_utf16::Utf8ToUtf16;
use oxc_parser::{ParseOptions, Parser};
use oxc_span::SourceType;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

/// A JSON value whose objects keep their key order.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(f64),
    String(Box<str>),
    Array(Vec<Value>),
    Object(Vec<(Box<str>, Value)>),
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Object(fields) => {
                fields.iter().find(|(name, _)| &**name == key).map(|(_, value)| value)
            }
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            _ => None,
        }
    }

    /// The `type` of an ESTree node, or `None` when this is not a node.
    pub fn node_type(&self) -> Option<&str> {
        self.get("type").and_then(Self::as_str)
    }

    pub fn is_type(&self, node_type: &str) -> bool {
        self.node_type() == Some(node_type)
    }

    /// A node field that is itself a node.
    pub fn child(&self, key: &str) -> Option<&Self> {
        self.get(key).filter(|value| value.node_type().is_some())
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "ESTree offsets are non-negative integers below 2^32"
    )]
    fn offset(&self, key: &str) -> u32 {
        match self.get(key) {
            Some(Self::Number(number)) => *number as u32,
            _ => 0,
        }
    }

    pub fn start(&self) -> u32 {
        self.offset("start")
    }

    pub fn end(&self) -> u32 {
        self.offset("end")
    }
}

struct ValueVisitor;

impl<'de> Visitor<'de> for ValueVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    #[expect(clippy::cast_precision_loss, reason = "JSON numbers are JavaScript doubles")]
    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Number(value as f64))
    }

    #[expect(clippy::cast_precision_loss, reason = "JSON numbers are JavaScript doubles")]
    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Value, E> {
        Ok(Value::Number(value as f64))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        Ok(Value::Number(value))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.into()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Value, E> {
        Ok(Value::String(value.into_boxed_str()))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut fields = Vec::new();
        while let Some((key, value)) = map.next_entry::<String, Value>()? {
            fields.push((key.into_boxed_str(), value));
        }
        Ok(Value::Object(fields))
    }
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ValueVisitor)
    }
}

/// A comment, with UTF-16 offsets.
#[derive(Debug, Clone, Copy)]
pub struct Comment {
    /// Offset just past the comment.
    pub end: u32,
    /// UTF-8 byte range of the comment text, delimiters included.
    pub byte_start: u32,
    /// UTF-8 byte end of the comment.
    pub byte_end: u32,
}

/// The parsed program and its comments.
pub struct Parsed {
    pub program: Value,
    pub comments: Vec<Comment>,
}

/// Parse `source` as a module (Rollup's `parseAst` mode) into ESTree.
pub fn parse(source: &str) -> Result<Parsed, String> {
    let allocator = Allocator::default();
    let options = ParseOptions { preserve_parens: false, ..ParseOptions::default() };
    let parsed = Parser::new(&allocator, source, SourceType::mjs()).with_options(options).parse();
    if parsed.fatal_error || parsed.diagnostics.has_errors() {
        let messages: Vec<String> = parsed.diagnostics.errors().map(ToString::to_string).collect();
        return Err(if messages.is_empty() {
            "parser panicked".to_owned()
        } else {
            messages.join("; ")
        });
    }
    let mut program = parsed.program;
    let byte_comments: Vec<(u32, u32)> =
        program.comments.iter().map(|comment| (comment.span.start, comment.span.end)).collect();
    let table = Utf8ToUtf16::new(source);
    table.convert_program_and_comments(&mut program);
    let comments = program
        .comments
        .iter()
        .zip(byte_comments)
        .map(|(comment, (byte_start, byte_end))| Comment {
            end: comment.span.end,
            byte_start,
            byte_end,
        })
        .collect();
    let json = program.to_estree_json(false, false);
    let mut deserializer = serde_json::Deserializer::from_str(&json);
    // ESTree nests two JSON levels per AST level; real modules exceed
    // serde_json's default limit of 128. Callers run on a large stack.
    deserializer.disable_recursion_limit();
    let program = Value::deserialize(&mut deserializer).map_err(|error| error.to_string())?;
    deserializer.end().map_err(|error| error.to_string())?;
    Ok(Parsed { program, comments })
}
