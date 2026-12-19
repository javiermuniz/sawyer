//! TypeScript-style declarations for the script API.
//!
//! The model reads these declarations in the `exec` description. Each
//! tool becomes one async method on the global `tools` object. The argument
//! type comes from the JSON Schema of the tool.
//!
//! Each tool of a configured MCP server becomes one async method on the
//! global `mcp` object, in the object of its server: see
//! [`mcp_declarations`].

use serde_json::{Map, Value};

use crate::engine::{ServerDeclarations, ServerSpec, ToolSpec};

/// Render the declaration of the global `tools` object.
pub fn typescript_declarations(tools: &[ToolSpec]) -> String {
    let mut out = String::from("declare const tools: {\n");
    for tool in tools {
        push_method(&mut out, tool, 2, true);
    }
    out.push_str("};");
    out
}

/// Render the declaration of the global `mcp` object in at most `max_bytes`
/// bytes.
///
/// Each server is one object, and each tool is one async method of that
/// object: `mcp.<server>.<tool>(args)`. Servers with the same name share
/// one object. A server with no tool is not in the declaration.
///
/// The declaration never changes a name. A name that is not an identifier
/// is a key in quotes, and a script uses bracket access for it:
/// `mcp["my-server"]["create-issue"](args)`. Thus two names that are
/// different in one character are two different keys. For example,
/// `my-server` and `my_server` are two servers.
///
/// The declaration has one of two levels of detail, the same for each
/// server:
/// 1. The doc comment of each tool and of each property.
/// 2. The doc comment of each tool only, if level 1 is above the limit.
///
/// If level 2 is also above the limit, whole servers stay out. The function
/// takes the servers in the order of the configuration, and it keeps each
/// server that still has room. A server always keeps the type of each
/// argument: a tool with no argument types cannot be called.
///
/// The limit is for the size of the description that the model reads. It is
/// not a check of a call: the run checks the arguments of each call with the
/// full schema of the tool.
pub fn mcp_declarations(servers: &[ServerSpec], max_bytes: usize) -> ServerDeclarations {
    const OPEN: &str = "declare const mcp: {\n";
    const CLOSE: &str = "};";
    // One entry for each name, in the order of the first server with it.
    let mut names: Vec<&str> = Vec::new();
    for server in servers {
        if !server.tools.is_empty() && !names.contains(&server.name.as_str()) {
            names.push(&server.name);
        }
    }
    let block = |name: &str, property_docs: bool| {
        let mut out = format!("  {}: {{\n", key(name));
        for server in servers.iter().filter(|server| server.name == name) {
            for tool in &server.tools {
                push_method(&mut out, tool, 4, property_docs);
            }
        }
        out.push_str("  };\n");
        out
    };
    let fixed = OPEN.len() + CLOSE.len();
    let blocks = |property_docs: bool| -> Vec<String> {
        names
            .iter()
            .map(|name| block(name, property_docs))
            .collect()
    };
    let size = |blocks: &[String]| fixed + blocks.iter().map(String::len).sum::<usize>();
    let full = blocks(true);
    let (property_docs, blocks) = if size(&full) <= max_bytes {
        (true, full)
    } else {
        (false, blocks(false))
    };
    let mut declaration = ServerDeclarations {
        text: String::new(),
        property_docs,
        servers: Vec::new(),
        left_out: Vec::new(),
    };
    let mut body = String::new();
    for (name, block) in names.iter().zip(blocks) {
        if fixed + body.len() + block.len() <= max_bytes {
            body.push_str(&block);
            declaration.servers.push((*name).to_owned());
        } else {
            declaration.left_out.push((*name).to_owned());
        }
    }
    if !declaration.servers.is_empty() {
        declaration.text = format!("{OPEN}{body}{CLOSE}");
    }
    declaration
}

/// Append the declaration of one tool: an async method. `indent` is the
/// column of the method. `property_docs`: each property of the argument
/// gets its doc comment.
fn push_method(out: &mut String, tool: &ToolSpec, indent: usize, property_docs: bool) {
    push_doc(out, &tool.description, indent);
    // The argument is optional if the schema has no required property.
    let optional = if required_names(tool.parameters.get("required")).is_empty() {
        "?"
    } else {
        ""
    };
    out.push_str(&format!(
        "{}{}(args{optional}: {}): Promise<string>;\n",
        " ".repeat(indent),
        key(&tool.name),
        schema_type(&tool.parameters, indent, property_docs)
    ));
}

/// The TypeScript type for one JSON Schema. `indent` is the column of the
/// line that contains the type. `docs`: each property gets its doc comment.
fn schema_type(schema: &Value, indent: usize, docs: bool) -> String {
    let Some(object) = schema.as_object() else {
        return "unknown".into();
    };
    if let Some(value) = object.get("const") {
        return value.to_string();
    }
    if let Some(values) = object.get("enum").and_then(Value::as_array) {
        return union(values.iter().map(Value::to_string));
    }
    for keyword in ["anyOf", "oneOf"] {
        if let Some(options) = object.get(keyword).and_then(Value::as_array) {
            return union(
                options
                    .iter()
                    .map(|option| schema_type(option, indent, docs)),
            );
        }
    }
    match object.get("type") {
        Some(Value::String(name)) => named_type(name, object, indent, docs),
        Some(Value::Array(names)) => union(
            names
                .iter()
                .filter_map(Value::as_str)
                .map(|name| named_type(name, object, indent, docs)),
        ),
        _ if object.contains_key("properties") => object_type(object, indent, docs),
        _ => "unknown".into(),
    }
}

fn named_type(name: &str, schema: &Map<String, Value>, indent: usize, docs: bool) -> String {
    match name {
        "string" => "string".into(),
        "number" | "integer" => "number".into(),
        "boolean" => "boolean".into(),
        "null" => "null".into(),
        "array" => {
            let item = schema.get("items").map_or_else(
                || "unknown".into(),
                |items| schema_type(items, indent, docs),
            );
            // A union or an object needs the generic form to stay one type.
            if item.chars().all(|c| c.is_alphanumeric() || c == '_') {
                format!("{item}[]")
            } else {
                format!("Array<{item}>")
            }
        }
        "object" => object_type(schema, indent, docs),
        _ => "unknown".into(),
    }
}

fn object_type(schema: &Map<String, Value>, indent: usize, docs: bool) -> String {
    let empty = Map::new();
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let extra = schema.get("additionalProperties");
    if properties.is_empty() {
        return match extra {
            Some(Value::Bool(false)) => "{}".into(),
            Some(value @ Value::Object(_)) => {
                format!("Record<string, {}>", schema_type(value, indent, docs))
            }
            _ => "Record<string, unknown>".into(),
        };
    }
    let required = required_names(schema.get("required"));
    let inner = indent + 2;
    let pad = " ".repeat(inner);
    let mut out = String::from("{\n");
    // Show the required properties first.
    for wanted in [true, false] {
        for (name, property) in properties {
            if required.contains(&name.as_str()) != wanted {
                continue;
            }
            if let Some(text) = property
                .get("description")
                .and_then(Value::as_str)
                .filter(|_| docs)
            {
                push_doc(&mut out, text, inner);
            }
            let mark = if wanted { "" } else { "?" };
            out.push_str(&format!(
                "{pad}{}{mark}: {};\n",
                key(name),
                schema_type(property, inner, docs)
            ));
        }
    }
    if let Some(value @ Value::Object(_)) = extra {
        out.push_str(&format!(
            "{pad}[key: string]: {};\n",
            schema_type(value, inner, docs)
        ));
    }
    out.push_str(&" ".repeat(indent));
    out.push('}');
    out
}

/// The names in a schema's `required` keyword.
fn required_names(required: Option<&Value>) -> Vec<&str> {
    required
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// Join the member types of a union. Equal members show one time.
fn union(members: impl Iterator<Item = String>) -> String {
    let mut seen: Vec<String> = Vec::new();
    for member in members {
        if !seen.contains(&member) {
            seen.push(member);
        }
    }
    if seen.is_empty() {
        "unknown".into()
    } else {
        seen.join(" | ")
    }
}

/// A property or method name. A name that is not an identifier gets quotes.
fn key(name: &str) -> String {
    let mut chars = name.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$');
    if first_ok && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$') {
        name.to_string()
    } else {
        Value::String(name.to_string()).to_string()
    }
}

/// Append a one-line doc comment. The text cannot end the comment early.
fn push_doc(out: &mut String, text: &str, indent: usize) {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return;
    }
    out.push_str(&format!(
        "{}/** {} */\n",
        " ".repeat(indent),
        text.replace("*/", "*\\/")
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec(name: &str, description: &str, parameters: Value) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: description.into(),
            parameters,
        }
    }

    #[test]
    fn a_tool_schema_becomes_an_async_method_with_typed_arguments() {
        let tools = [spec(
            "read",
            "Read the contents\nof a file.",
            json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "number", "description": "Maximum number of lines" },
                    "path": { "type": "string", "description": "Path to the file" }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        )];
        assert_eq!(
            typescript_declarations(&tools),
            "declare const tools: {\n  \
               /** Read the contents of a file. */\n  \
               read(args: {\n    \
                 /** Path to the file */\n    \
                 path: string;\n    \
                 /** Maximum number of lines */\n    \
                 limit?: number;\n  \
               }): Promise<string>;\n\
             };"
        );
    }

    #[test]
    fn the_argument_is_optional_when_no_property_is_required() {
        let tools = [spec(
            "ls",
            "",
            json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
        )];
        assert_eq!(
            typescript_declarations(&tools),
            "declare const tools: {\n  ls(args?: {\n    path?: string;\n  }): Promise<string>;\n};"
        );
    }

    #[test]
    fn schema_keywords_map_to_typescript_types() {
        let cases = [
            (json!({ "type": "integer" }), "number"),
            (json!({ "type": "boolean" }), "boolean"),
            (json!({ "type": ["string", "null"] }), "string | null"),
            (
                json!({ "type": "string", "enum": ["a", "b"] }),
                "\"a\" | \"b\"",
            ),
            (json!({ "const": 3 }), "3"),
            (
                json!({ "type": "array", "items": { "type": "string" } }),
                "string[]",
            ),
            (
                json!({ "type": "array", "items": { "type": ["string", "number"] } }),
                "Array<string | number>",
            ),
            (json!({ "type": "array" }), "unknown[]"),
            (
                json!({ "anyOf": [{ "type": "string" }, { "type": "number" }, { "type": "integer" }] }),
                "string | number",
            ),
            (json!({ "type": "object" }), "Record<string, unknown>"),
            (
                json!({ "type": "object", "additionalProperties": { "type": "boolean" } }),
                "Record<string, boolean>",
            ),
            (
                json!({ "type": "object", "additionalProperties": false }),
                "{}",
            ),
            (json!({}), "unknown"),
            (json!(true), "unknown"),
        ];
        for (schema, expected) in cases {
            assert_eq!(schema_type(&schema, 0, true), expected, "{schema}");
        }
    }

    #[test]
    fn nested_objects_indent_and_unusual_names_get_quotes() {
        let schema = json!({
            "type": "object",
            "properties": {
                "edits": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": { "old-text": { "type": "string" } },
                        "required": ["old-text"]
                    }
                }
            },
            "required": ["edits"]
        });
        assert_eq!(
            schema_type(&schema, 0, true),
            "{\n  edits: Array<{\n    \"old-text\": string;\n  }>;\n}"
        );
    }

    fn server(name: &str, tools: &[ToolSpec]) -> ServerSpec {
        ServerSpec {
            name: name.into(),
            tools: tools.to_vec(),
        }
    }

    /// A tool with one required property that has a doc comment.
    fn search(name: &str) -> ToolSpec {
        spec(
            name,
            "Search the issues.",
            json!({
                "type": "object",
                "properties": { "query": { "type": "string", "description": "The text to find" } },
                "required": ["query"]
            }),
        )
    }

    #[test]
    fn each_server_is_one_object_of_the_global_mcp() {
        let servers = [
            server("github", &[search("search")]),
            server("docs", &[spec("list", "", json!({ "type": "object" }))]),
        ];
        let declaration = mcp_declarations(&servers, usize::MAX);
        assert_eq!(
            declaration.text,
            "declare const mcp: {\n  \
               github: {\n    \
                 /** Search the issues. */\n    \
                 search(args: {\n      \
                   /** The text to find */\n      \
                   query: string;\n    \
                 }): Promise<string>;\n  \
               };\n  \
               docs: {\n    \
                 list(args?: Record<string, unknown>): Promise<string>;\n  \
               };\n\
             };"
        );
        assert!(declaration.property_docs);
        assert_eq!(declaration.servers, ["github", "docs"]);
        assert!(declaration.left_out.is_empty());
    }

    #[test]
    fn a_name_that_is_not_an_identifier_is_a_key_in_quotes_and_no_name_changes() {
        // `my-server` and `my_server` are different in one character. Each
        // one keeps its name, so they are two objects.
        let servers = [
            server("my-server", &[search("create-issue")]),
            server("my_server", &[search("create_issue")]),
            server("a \"b\"", &[search("1st")]),
        ];
        let text = mcp_declarations(&servers, usize::MAX).text;
        assert!(text.contains("\n  \"my-server\": {\n"), "{text}");
        assert!(text.contains("\n    \"create-issue\"(args: {\n"), "{text}");
        assert!(text.contains("\n  my_server: {\n"), "{text}");
        assert!(text.contains("\n    create_issue(args: {\n"), "{text}");
        assert!(text.contains("\n  \"a \\\"b\\\"\": {\n"), "{text}");
        assert!(text.contains("\n    \"1st\"(args: {\n"), "{text}");
    }

    #[test]
    fn servers_with_one_name_share_one_object_and_an_empty_server_is_absent() {
        let servers = [
            server("github", &[search("search")]),
            server("empty", &[]),
            server("github", &[search("find")]),
        ];
        let declaration = mcp_declarations(&servers, usize::MAX);
        assert_eq!(declaration.servers, ["github"]);
        assert_eq!(declaration.text.matches("github: {").count(), 1);
        let (first, second) = (
            declaration.text.find("search(args").unwrap(),
            declaration.text.find("find(args").unwrap(),
        );
        assert!(first < second);
        assert!(!declaration.text.contains("empty"));
    }

    #[test]
    fn above_the_limit_the_property_docs_go_and_the_types_stay() {
        let servers = [server("github", &[search("search")])];
        let full = mcp_declarations(&servers, usize::MAX);
        let short = mcp_declarations(&servers, full.text.len() - 1);
        assert!(!short.property_docs);
        assert_eq!(short.servers, ["github"]);
        assert!(short.left_out.is_empty());
        assert_eq!(
            short.text,
            "declare const mcp: {\n  \
               github: {\n    \
                 /** Search the issues. */\n    \
                 search(args: {\n      \
                   query: string;\n    \
                 }): Promise<string>;\n  \
               };\n\
             };"
        );
        // At the limit itself, the full declaration stays.
        assert_eq!(mcp_declarations(&servers, full.text.len()), full);
    }

    #[test]
    fn a_server_with_no_room_stays_out_and_a_later_server_with_room_stays_in() {
        let large: Vec<ToolSpec> = (0..20).map(|i| search(&format!("tool_{i}"))).collect();
        let servers = [
            server("first", &[search("search")]),
            server("large", &large),
            server("last", &[search("search_last")]),
        ];
        let without_large = [servers[0].clone(), servers[2].clone()];
        // The limit has room for the two small servers with no property doc.
        let small = {
            let full = mcp_declarations(&without_large, usize::MAX).text.len();
            mcp_declarations(&without_large, full - 1)
        };
        assert!(!small.property_docs);
        let declaration = mcp_declarations(&servers, small.text.len());
        assert_eq!(declaration.servers, ["first", "last"]);
        assert_eq!(declaration.left_out, ["large"]);
        assert_eq!(declaration.text, small.text);
    }

    #[test]
    fn a_declaration_is_never_above_its_limit() {
        let servers = [
            server("github", &[search("search"), search("find")]),
            server("my-server", &[search("create-issue")]),
            server(
                "docs",
                &[spec("list", "List the pages.", json!({ "type": "object" }))],
            ),
        ];
        let full = mcp_declarations(&servers, usize::MAX).text.len();
        for limit in 0..=full + 1 {
            let declaration = mcp_declarations(&servers, limit);
            assert!(declaration.text.len() <= limit, "{limit}");
            // Each server is in the declaration, or it is in the other list.
            assert_eq!(
                declaration.servers.len() + declaration.left_out.len(),
                servers.len(),
                "{limit}"
            );
            assert_eq!(declaration.text.is_empty(), declaration.servers.is_empty());
            for name in &declaration.left_out {
                assert!(!declaration.text.contains(&format!("  {}: {{", key(name))));
            }
        }
        let none = mcp_declarations(&servers, 0);
        assert_eq!(none.left_out, ["github", "my-server", "docs"]);
    }

    #[test]
    fn a_description_cannot_end_the_comment() {
        let mut out = String::new();
        push_doc(&mut out, "ends */ early", 0);
        assert_eq!(out, "/** ends *\\/ early */\n");
    }
}
