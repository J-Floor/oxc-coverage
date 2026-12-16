//! The `ignoreNode` rules `@vitest/coverage-v8` 5.1 passes to
//! `ast-v8-to-istanbul`: Vite SSR import/export helpers, CommonJS interop,
//! in-source tests and `import.meta.env` assignments are not user code.

use super::estree::Value;
use super::{IgnoreDecision, NodeKind};

fn identifier_named(node: Option<&Value>, test: impl Fn(&str) -> bool) -> bool {
    node.is_some_and(|node| node.is_type("Identifier"))
        && node.and_then(|node| node.get("name")).and_then(Value::as_str).is_some_and(test)
}

fn is_import_meta(node: Option<&Value>) -> bool {
    let Some(node) = node.filter(|node| node.is_type("MetaProperty")) else { return false };
    identifier_named(node.child("meta"), |name| name == "import")
        && identifier_named(node.child("property"), |name| name == "meta")
}

fn assignment_left(node: &Value) -> Option<&Value> {
    let expression = node.child("expression")?;
    if !expression.is_type("AssignmentExpression") {
        return None;
    }
    expression.child("left").filter(|left| left.is_type("MemberExpression"))
}

pub fn ignore_node(node: &Value, kind: NodeKind) -> IgnoreDecision {
    let statement = kind == NodeKind::Statement;
    match node.node_type() {
        Some("VariableDeclarator") if statement => variable_declarator(node),
        Some("ExpressionStatement") if statement => expression_statement(node),
        Some("ConditionalExpression") if kind == NodeKind::Branch => cjs_interop_ternary(node),
        Some("IfStatement") if matches!(kind, NodeKind::Branch | NodeKind::Statement) => {
            in_source_test(node)
        }
        _ => IgnoreDecision::Keep,
    }
}

fn variable_declarator(node: &Value) -> IgnoreDecision {
    let id = node.child("id");
    // SSR transformed imports and `export default`.
    if identifier_named(id, |name| {
        name.starts_with("__vite_ssr_import_") || name == "__vite_ssr_export_default__"
    }) {
        return IgnoreDecision::Ignore;
    }
    let init = node.child("init");
    // SSR transformed import binding: `__vite_ssr_import_0__.x.y`.
    if let Some(init) = init.filter(|init| init.is_type("MemberExpression"))
        && let Some(object) =
            init.child("object").filter(|object| object.is_type("MemberExpression"))
        && identifier_named(object.child("object"), |name| name.starts_with("__vite_ssr_import_"))
    {
        return IgnoreDecision::Ignore;
    }
    // CommonJS namespace imports wrapped in an interop helper.
    if let Some(init) = init.filter(|init| init.is_type("CallExpression"))
        && init.child("callee").is_some_and(|callee| callee.is_type("ArrowFunctionExpression"))
        && let Some(Value::Array(arguments)) = init.get("arguments")
        && identifier_named(arguments.first(), |name| name.starts_with("__vite__cjsImport"))
    {
        return IgnoreDecision::IgnoreNested;
    }
    IgnoreDecision::Keep
}

fn expression_statement(node: &Value) -> IgnoreDecision {
    if let Some(left) = assignment_left(node) {
        let object = left.child("object");
        // SSR transformed exports, and SSR mode's `import.meta.env =`.
        if identifier_named(object, |name| {
            name == "__vite_ssr_exports__" || name == "__vite_ssr_import_meta__"
        }) {
            return IgnoreDecision::Ignore;
        }
        // Browser mode's `import.meta.env =`.
        if is_import_meta(object) && identifier_named(left.child("property"), |name| name == "env")
        {
            return IgnoreDecision::Ignore;
        }
    }
    // SWC's decorators.
    if let Some(expression) = node.child("expression").filter(|e| e.is_type("CallExpression"))
        && identifier_named(expression.child("callee"), |name| name == "_ts_decorate")
    {
        return IgnoreDecision::IgnoreNested;
    }
    IgnoreDecision::Keep
}

fn cjs_interop_ternary(node: &Value) -> IgnoreDecision {
    let Some(mut test) = node.child("test") else { return IgnoreDecision::Keep };
    if test.is_type("UnaryExpression")
        && test.get("operator").and_then(Value::as_str) == Some("!")
        && let Some(argument) = test.child("argument")
    {
        test = argument;
    }
    let interop = test.is_type("MemberExpression")
        && identifier_named(test.child("object"), |name| name.starts_with("__vite__cjsImport"))
        && identifier_named(test.child("property"), |name| name == "__esModule");
    if interop { IgnoreDecision::Ignore } else { IgnoreDecision::Keep }
}

/// `if (import.meta.vitest)` blocks.
fn in_source_test(node: &Value) -> IgnoreDecision {
    let Some(test) = node.child("test").filter(|test| test.is_type("MemberExpression")) else {
        return IgnoreDecision::Keep;
    };
    if !identifier_named(test.child("property"), |name| name == "vitest") {
        return IgnoreDecision::Keep;
    }
    let object = test.child("object");
    if identifier_named(object, |name| name == "__vite_ssr_import_meta__") || is_import_meta(object)
    {
        return IgnoreDecision::IgnoreNested;
    }
    IgnoreDecision::Keep
}
