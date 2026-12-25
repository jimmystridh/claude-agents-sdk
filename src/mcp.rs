//! MCP (Model Context Protocol) tool support.
//!
//! This module provides types for tools that run in-process rather than in an
//! external server. Claude can call them once their server is in
//! [`ClaudeAgentOptions::mcp_servers`], as `mcp__<key of the server>__<tool>`.
//!
//! Claude gets every failure as an error result: one that the tool returns, a panic,
//! an unknown tool, and arguments that don't fit the [`ToolInputSchema`]. Of the
//! schema, only the required properties and the `type` of each property are checked.
//!
//! [`ClaudeAgentOptions::mcp_servers`]: crate::ClaudeAgentOptions::mcp_servers
//!
//! # Feature Flag
//!
//! This module requires the `mcp` feature to be enabled:
//!
//! ```toml
//! [dependencies]
//! claude-agents-sdk = { version = "0.2", features = ["mcp"] }
//! ```

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// For the code that [`tool!`](crate::tool) generates.
#[doc(hidden)]
pub use serde_json;

/// Content type for tool responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ToolContent {
    /// Text content.
    #[serde(rename = "text")]
    Text {
        /// The text content.
        text: String,
    },
    /// Image content.
    #[serde(rename = "image")]
    Image {
        /// Base64-encoded image data.
        data: String,
        /// MIME type of the image.
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
}

impl ToolContent {
    /// Create a text content item.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    /// Create an image content item.
    pub fn image(data: impl Into<String>, mime_type: impl Into<String>) -> Self {
        Self::Image {
            data: data.into(),
            mime_type: mime_type.into(),
        }
    }
}

/// Result from a tool execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    /// Content items returned by the tool.
    pub content: Vec<ToolContent>,
    /// Whether the result is an error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

impl ToolResult {
    /// Create a successful text result.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![ToolContent::text(text)],
            is_error: None,
        }
    }

    /// Create an error result.
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: vec![ToolContent::text(message)],
            is_error: Some(true),
        }
    }

    /// Create a result with multiple content items.
    pub fn with_content(content: Vec<ToolContent>) -> Self {
        Self {
            content,
            is_error: None,
        }
    }
}

/// Hints describing tool behavior for clients.
///
/// All properties are hints and not guaranteed to faithfully describe tool behavior.
/// Clients should not make tool use decisions based solely on annotations from
/// untrusted servers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolAnnotations {
    /// A human-readable title for the tool.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// If true, the tool does not modify its environment. Default: false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    /// If true, the tool may perform destructive updates. Default: true.
    /// Only meaningful when `read_only_hint` is false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    /// If true, calling the tool repeatedly with the same arguments has no
    /// additional effect. Default: false.
    /// Only meaningful when `read_only_hint` is false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,
    /// If true, the tool may interact with an open world of external entities.
    /// Default: true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
}

/// Input schema for a tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolInputSchema {
    /// JSON Schema type (usually "object").
    #[serde(rename = "type")]
    pub schema_type: String,
    /// Property definitions.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub properties: HashMap<String, Value>,
    /// Required property names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required: Vec<String>,
}

impl ToolInputSchema {
    /// Create a new object schema.
    pub fn object() -> Self {
        Self {
            schema_type: "object".to_string(),
            properties: HashMap::new(),
            required: Vec::new(),
        }
    }

    /// Add a string property.
    pub fn string_property(
        mut self,
        name: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        self.properties.insert(
            name.into(),
            serde_json::json!({
                "type": "string",
                "description": description.into()
            }),
        );
        self
    }

    /// Add a number property.
    pub fn number_property(
        mut self,
        name: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        self.properties.insert(
            name.into(),
            serde_json::json!({
                "type": "number",
                "description": description.into()
            }),
        );
        self
    }

    /// Add a boolean property.
    pub fn boolean_property(
        mut self,
        name: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        self.properties.insert(
            name.into(),
            serde_json::json!({
                "type": "boolean",
                "description": description.into()
            }),
        );
        self
    }

    /// Add a required property name.
    pub fn required_property(mut self, name: impl Into<String>) -> Self {
        self.required.push(name.into());
        self
    }

    /// Add an argument of the [`tool!`](crate::tool) macro. A type that isn't known here
    /// accepts any value, so that parsing it decides.
    #[doc(hidden)]
    pub fn rust_argument(mut self, name: &str, rust_type: &str) -> Self {
        let rust_type = rust_type.replace(' ', "");
        let optional = rust_type
            .strip_prefix("Option<")
            .and_then(|inner| inner.strip_suffix('>'));

        let schema = match optional.unwrap_or(&rust_type) {
            "String" => serde_json::json!({"type": "string"}),
            "bool" => serde_json::json!({"type": "boolean"}),
            "f32" | "f64" => serde_json::json!({"type": "number"}),
            "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64"
            | "u128" | "usize" => serde_json::json!({"type": "integer"}),
            list if list.starts_with("Vec<") => serde_json::json!({"type": "array"}),
            _ => serde_json::json!({}),
        };

        self.properties.insert(name.to_string(), schema);
        if optional.is_none() {
            self.required.push(name.to_string());
        }
        self
    }

    /// Check the required properties and the type of each property.
    pub(crate) fn check(&self, arguments: &Value) -> Result<(), String> {
        let Some(arguments) = arguments.as_object() else {
            return Err("the arguments are not an object".to_string());
        };
        if let Some(name) = self
            .required
            .iter()
            .find(|name| !arguments.contains_key(*name))
        {
            return Err(format!("'{name}' is a required property"));
        }
        for (name, value) in arguments {
            let schema = self.properties.get(name);
            if let Some(expected) = schema.and_then(|schema| schema["type"].as_str()) {
                if !has_type(value, expected) {
                    return Err(format!("'{name}' is not of type '{expected}'"));
                }
            }
        }
        Ok(())
    }
}

/// Whether a value has a type of JSON Schema. Types that aren't known fit every value.
fn has_type(value: &Value, expected: &str) -> bool {
    match expected {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.as_f64().is_some_and(|number| number.fract() == 0.0),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "null" => value.is_null(),
        _ => true,
    }
}

/// Type alias for tool handler functions.
pub type ToolHandler =
    Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = ToolResult> + Send>> + Send + Sync>;

/// SDK MCP tool definition.
///
/// Represents a tool that runs in-process.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SdkMcpTool {
    /// Tool name.
    pub name: String,
    /// Tool description.
    pub description: String,
    /// Input schema.
    pub input_schema: ToolInputSchema,
    /// Handler function.
    #[serde(skip)]
    pub handler: ToolHandler,
    /// Optional annotations describing tool behavior.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<ToolAnnotations>,
}

impl SdkMcpTool {
    /// Create a new tool.
    pub fn new<F, Fut>(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: ToolInputSchema,
        handler: F,
    ) -> Self
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ToolResult> + Send + 'static,
    {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
            handler: Arc::new(move |input| Box::pin(handler(input))),
            annotations: None,
        }
    }

    /// Set annotations on this tool.
    pub fn with_annotations(mut self, annotations: ToolAnnotations) -> Self {
        self.annotations = Some(annotations);
        self
    }
}

impl std::fmt::Debug for SdkMcpTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SdkMcpTool")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("input_schema", &self.input_schema)
            .finish()
    }
}

/// Configuration for an SDK MCP server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpSdkServerConfig {
    /// Server type (always "sdk").
    #[serde(rename = "type", default = "default_server_type")]
    pub server_type: String,
    /// Server name.
    pub name: String,
    /// Server version.
    #[serde(default = "default_server_version")]
    pub version: String,
    /// Tools that Claude can call. They stay in this process.
    #[serde(skip)]
    pub tools: Vec<SdkMcpTool>,
}

fn default_server_type() -> String {
    "sdk".to_string()
}

fn default_server_version() -> String {
    "1.0.0".to_string()
}

/// Create an SDK MCP server configuration.
///
/// # Arguments
///
/// * `name` - Server name
/// * `version` - Server version
/// * `tools` - List of tools to register
///
/// # Returns
///
/// A tuple of (config, tools). The config holds the tools and goes into
/// [`ClaudeAgentOptions::mcp_servers`](crate::ClaudeAgentOptions::mcp_servers). The second
/// value is a copy of the tools.
///
/// # Examples
///
/// ```rust,no_run
/// use claude_agents_sdk::mcp::{create_sdk_mcp_server, SdkMcpTool, ToolInputSchema, ToolResult};
/// use claude_agents_sdk::{ClaudeAgentOptions, McpServerConfig, McpServersConfig};
/// use std::collections::HashMap;
///
/// let calculator = SdkMcpTool::new(
///     "add",
///     "Add two numbers",
///     ToolInputSchema::object()
///         .number_property("a", "First number")
///         .number_property("b", "Second number")
///         .required_property("a")
///         .required_property("b"),
///     |input| async move {
///         let a = input.get("a").and_then(|v| v.as_f64()).unwrap_or(0.0);
///         let b = input.get("b").and_then(|v| v.as_f64()).unwrap_or(0.0);
///         ToolResult::text(format!("{}", a + b))
///     },
/// );
///
/// let (config, _) = create_sdk_mcp_server("calculator", "1.0.0", vec![calculator]);
///
/// let mut options =
///     ClaudeAgentOptions::new().with_allowed_tools(vec!["mcp__calc__add".to_string()]);
/// options.mcp_servers = McpServersConfig::Map(HashMap::from([(
///     "calc".to_string(),
///     McpServerConfig::Sdk(config),
/// )]));
/// ```
pub fn create_sdk_mcp_server(
    name: impl Into<String>,
    version: impl Into<String>,
    tools: Vec<SdkMcpTool>,
) -> (McpSdkServerConfig, Vec<SdkMcpTool>) {
    let config = McpSdkServerConfig {
        server_type: "sdk".to_string(),
        name: name.into(),
        version: version.into(),
        tools: tools.clone(),
    };

    (config, tools)
}

/// Macro for defining tools with a simpler syntax.
///
/// The doc comment becomes the description that Claude sees. Arguments are required unless
/// their type is an `Option`.
///
/// # Examples
///
/// ```rust
/// use claude_agents_sdk::tool;
///
/// let add = tool! {
///     /// Add two numbers together.
///     fn add(a: f64, b: f64) -> ToolResult {
///         ToolResult::text(format!("{}", a + b))
///     }
/// };
/// assert_eq!(add.description, "Add two numbers together.");
/// ```
#[macro_export]
macro_rules! tool {
    (
        $(#[doc = $doc:literal])*
        fn $name:ident($($arg:ident: $type:ty),*) -> $ret:ty $body:block
    ) => {
        {
            use $crate::mcp::{SdkMcpTool, ToolInputSchema, ToolResult};

            let mut schema = ToolInputSchema::object();
            $(
                schema = schema.rust_argument(stringify!($arg), stringify!($type));
            )*

            let doc_lines: &[&str] = &[$($doc),*];
            let description: Vec<&str> = doc_lines
                .iter()
                .map(|line| line.strip_prefix(' ').unwrap_or(line))
                .collect();

            SdkMcpTool::new(
                stringify!($name),
                description.join("\n"),
                schema,
                |input: $crate::mcp::serde_json::Value| async move {
                    $(
                        let $arg: $type = match $crate::mcp::serde_json::from_value(
                            input.get(stringify!($arg)).cloned().unwrap_or_default()
                        ) {
                            Ok(value) => value,
                            Err(e) => {
                                return ToolResult::error(format!(
                                    "Invalid argument '{}': {}",
                                    stringify!($arg),
                                    e
                                ))
                            }
                        };
                    )*
                    $body
                },
            )
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tool_content_text() {
        let content = ToolContent::text("Hello");
        match content {
            ToolContent::Text { text } => assert_eq!(text, "Hello"),
            _ => panic!("Expected text content"),
        }
    }

    #[test]
    fn test_tool_result_text() {
        let result = ToolResult::text("Success");
        assert_eq!(result.content.len(), 1);
        assert!(result.is_error.is_none());
    }

    #[test]
    fn test_tool_result_error() {
        let result = ToolResult::error("Something went wrong");
        assert_eq!(result.is_error, Some(true));
    }

    #[test]
    fn test_input_schema_builder() {
        let schema = ToolInputSchema::object()
            .string_property("name", "The name")
            .number_property("age", "The age")
            .required_property("name");

        assert_eq!(schema.schema_type, "object");
        assert!(schema.properties.contains_key("name"));
        assert!(schema.properties.contains_key("age"));
        assert!(schema.required.contains(&"name".to_string()));
    }

    #[test]
    fn test_create_sdk_server() {
        let tool = SdkMcpTool::new("test", "Test tool", ToolInputSchema::object(), |_| async {
            ToolResult::text("ok")
        });

        let (config, tools) = create_sdk_mcp_server("test-server", "1.0.0", vec![tool]);

        assert_eq!(config.server_type, "sdk");
        assert_eq!(config.name, "test-server");
        assert_eq!(config.version, "1.0.0");
        assert_eq!(tools.len(), 1);
    }

    #[test]
    fn test_tool_annotations_default() {
        let annotations = ToolAnnotations::default();
        assert!(annotations.title.is_none());
        assert!(annotations.read_only_hint.is_none());
        assert!(annotations.destructive_hint.is_none());
        assert!(annotations.idempotent_hint.is_none());
        assert!(annotations.open_world_hint.is_none());
    }

    #[test]
    fn test_tool_annotations_serialization() {
        let annotations = ToolAnnotations {
            title: Some("My Tool".to_string()),
            read_only_hint: Some(true),
            destructive_hint: Some(false),
            idempotent_hint: Some(true),
            open_world_hint: Some(false),
        };

        let json = serde_json::to_value(&annotations).unwrap();
        assert_eq!(json["title"], "My Tool");
        assert_eq!(json["readOnlyHint"], true);
        assert_eq!(json["destructiveHint"], false);
        assert_eq!(json["idempotentHint"], true);
        assert_eq!(json["openWorldHint"], false);
    }

    #[test]
    fn test_tool_annotations_skips_none() {
        let annotations = ToolAnnotations {
            read_only_hint: Some(true),
            ..Default::default()
        };

        let json = serde_json::to_value(&annotations).unwrap();
        assert_eq!(json["readOnlyHint"], true);
        assert!(json.get("title").is_none());
        assert!(json.get("destructiveHint").is_none());
    }

    #[test]
    fn test_sdk_mcp_tool_with_annotations() {
        let tool = SdkMcpTool::new("test", "Test tool", ToolInputSchema::object(), |_| async {
            ToolResult::text("ok")
        })
        .with_annotations(ToolAnnotations {
            read_only_hint: Some(true),
            ..Default::default()
        });

        assert!(tool.annotations.is_some());
        assert_eq!(tool.annotations.unwrap().read_only_hint, Some(true));
    }

    #[test]
    fn test_sdk_mcp_tool_no_annotations_by_default() {
        let tool = SdkMcpTool::new("test", "Test tool", ToolInputSchema::object(), |_| async {
            ToolResult::text("ok")
        });

        assert!(tool.annotations.is_none());
    }
}
