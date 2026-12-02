use std::{fmt, future::Future, sync::Arc};

use futures::future::BoxFuture;
use schemars::{generate::SchemaSettings, JsonSchema};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{Map, Value};
use tauri::{AppHandle, Runtime};

use crate::{output::ToolOutput, running::Progress};

/// Whether a tool only reads data or changes something.
///
/// Write tools ask the user for confirmation before they run, unless the user
/// allowed the tool permanently in the app's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Read,
    Write,
}

/// What a tool handler returns.
pub type ToolResult = Result<ToolOutput, ToolError>;

/// An error that is sent back to the agent as a tool result with `isError: true`.
///
/// Write the message for the model: say what went wrong and what to try instead.
/// Any `std::error::Error` converts into a `ToolError`, so `?` works in handlers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError {
    message: String,
}

impl ToolError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// The arguments did not match what the tool expects.
    pub fn invalid_arguments(detail: impl fmt::Display) -> Self {
        Self::new(format!(
            "Invalid arguments: {detail}. Check the tool's input schema and try again."
        ))
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

// ToolError deliberately does not implement std::error::Error, which keeps this
// blanket conversion coherent (the same approach anyhow uses).
impl<E: std::error::Error> From<E> for ToolError {
    fn from(error: E) -> Self {
        Self::new(error.to_string())
    }
}

/// Receives the progress a tool reports while it runs.
pub(crate) type ProgressFn = Arc<dyn Fn(Progress) + Send + Sync>;

/// Reports progress of one call from anywhere: clone it into a blocking task,
/// a worker thread or a callback that must be `'static`. Get it with
/// [`ToolContext::progress_reporter`]. Reports after the call ended are ignored.
#[derive(Clone)]
pub struct ProgressReporter(ProgressFn);

impl ProgressReporter {
    /// Same as [`ToolContext::progress`].
    pub fn report(&self, progress: f64, total: Option<f64>, message: Option<&str>) {
        (self.0)(Progress {
            progress,
            total,
            message: message.map(str::to_string),
        });
    }
}

impl fmt::Debug for ProgressReporter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProgressReporter")
    }
}

/// Passed to every Rust tool handler.
pub struct ToolContext<R: Runtime> {
    app: AppHandle<R>,
    tool: String,
    max_response_bytes: usize,
    progress: ProgressReporter,
}

impl<R: Runtime> ToolContext<R> {
    pub(crate) fn new(
        app: AppHandle<R>,
        tool: String,
        max_response_bytes: usize,
        progress: ProgressFn,
    ) -> Self {
        Self {
            app,
            tool,
            max_response_bytes,
            progress: ProgressReporter(progress),
        }
    }

    /// Tell the user, and the agent if its client asked for it, how far a long
    /// call got. `progress` should grow with every report; pass `total` when
    /// it is known. The app shows the latest report in its activity indicator.
    /// Reports closer than 100 ms to the previous one are dropped, except the
    /// one that reaches `total`.
    ///
    /// ```ignore
    /// for (index, file) in files.iter().enumerate() {
    ///     ctx.progress(index as f64, Some(files.len() as f64), Some(&format!("Fetching {file}")));
    ///     fetch(file).await?;
    /// }
    /// ```
    pub fn progress(&self, progress: f64, total: Option<f64>, message: Option<&str>) {
        self.progress.report(progress, total, message);
    }

    /// A cloneable, `'static` handle for reporting progress from other tasks
    /// or threads, for example a scan running in `spawn_blocking`.
    pub fn progress_reporter(&self) -> ProgressReporter {
        self.progress.clone()
    }

    /// The app handle, for example to reach managed state with `ctx.app().state::<T>()`.
    pub fn app(&self) -> &AppHandle<R> {
        &self.app
    }

    /// Name of the tool being called.
    pub fn tool_name(&self) -> &str {
        &self.tool
    }

    /// The response size limit. Larger results are truncated, so size pages to fit.
    pub fn max_response_bytes(&self) -> usize {
        self.max_response_bytes
    }
}

/// Arguments for tools that take no input.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NoArgs {}

pub(crate) type Handler<R> =
    Arc<dyn Fn(ToolContext<R>, Value) -> BoxFuture<'static, ToolResult> + Send + Sync>;
pub(crate) type SummaryFn<R> =
    Arc<dyn Fn(&AppHandle<R>, &Value) -> Result<String, ToolError> + Send + Sync>;

/// A tool implemented in Rust.
///
/// ```ignore
/// Tool::read("search_logs", "Search the loaded logs.", |ctx, args: SearchArgs| async move {
///     let index = ctx.app().state::<LogIndex>();
///     json(&index.search(&args))
/// })
/// ```
pub struct Tool<R: Runtime> {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) access: Access,
    pub(crate) input_schema: Map<String, Value>,
    pub(crate) handler: Handler<R>,
    pub(crate) summary: Option<SummaryFn<R>>,
}

impl<R: Runtime> Tool<R> {
    /// A tool that only reads. The input schema is derived from `A` with `schemars`.
    pub fn read<A, F, Fut>(
        name: impl Into<String>,
        description: impl Into<String>,
        handler: F,
    ) -> Self
    where
        A: DeserializeOwned + JsonSchema + Send + 'static,
        F: Fn(ToolContext<R>, A) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ToolResult> + Send + 'static,
    {
        Self::new(name, description, Access::Read, handler)
    }

    /// A tool that changes state. The user confirms each call unless they allowed the tool.
    pub fn write<A, F, Fut>(
        name: impl Into<String>,
        description: impl Into<String>,
        handler: F,
    ) -> Self
    where
        A: DeserializeOwned + JsonSchema + Send + 'static,
        F: Fn(ToolContext<R>, A) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ToolResult> + Send + 'static,
    {
        Self::new(name, description, Access::Write, handler)
    }

    /// A tool with an explicit access level.
    ///
    /// To work with raw JSON, use `serde_json::Value` as `A` and set the schema
    /// with [`Tool::input_schema`].
    pub fn new<A, F, Fut>(
        name: impl Into<String>,
        description: impl Into<String>,
        access: Access,
        handler: F,
    ) -> Self
    where
        A: DeserializeOwned + JsonSchema + Send + 'static,
        F: Fn(ToolContext<R>, A) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ToolResult> + Send + 'static,
    {
        let handler: Handler<R> =
            Arc::new(move |ctx, value| match serde_json::from_value::<A>(value) {
                Ok(args) => Box::pin(handler(ctx, args)),
                Err(error) => {
                    Box::pin(std::future::ready(Err(ToolError::invalid_arguments(error))))
                }
            });
        Self {
            name: name.into(),
            description: description.into(),
            access,
            input_schema: schema_for::<A>(),
            handler,
            summary: None,
        }
    }

    /// Replace the derived input schema. The root must be a JSON object schema.
    pub fn input_schema(mut self, schema: Value) -> Self {
        self.input_schema = normalize_schema(schema);
        self
    }

    /// Text shown in the confirmation dialog for a write tool, built from the arguments.
    ///
    /// Use it to name what matters, for example the target environment. If the
    /// arguments do not deserialize into `A`, the call is refused without asking.
    pub fn confirm_summary<A, F>(self, summary: F) -> Self
    where
        A: DeserializeOwned,
        F: Fn(A) -> String + Send + Sync + 'static,
    {
        self.confirm_summary_with(move |_, args| Ok(summary(args)))
    }

    /// Like [`Tool::confirm_summary`], with access to the app and the option to refuse.
    ///
    /// Use the `AppHandle` to describe what will really happen (resolved names,
    /// current values). Return an error to reject the call before the user is
    /// asked: the message goes back to the agent as a tool error.
    pub fn confirm_summary_with<A, F>(mut self, summary: F) -> Self
    where
        A: DeserializeOwned,
        F: Fn(&AppHandle<R>, A) -> Result<String, ToolError> + Send + Sync + 'static,
    {
        self.summary = Some(Arc::new(move |app, value| {
            let args =
                serde_json::from_value::<A>(value.clone()).map_err(ToolError::invalid_arguments)?;
            summary(app, args)
        }));
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn access(&self) -> Access {
        self.access
    }
}

fn schema_for<A: JsonSchema>() -> Map<String, Value> {
    let generator = SchemaSettings::draft2020_12()
        .with(|settings| {
            settings.meta_schema = None;
            settings.inline_subschemas = true;
        })
        .into_generator();
    let mut schema = Value::from(generator.into_root_schema_for::<A>());
    if let Some(object) = schema.as_object_mut() {
        // The Rust type name is noise for the model.
        object.remove("title");
    }
    normalize_schema(schema)
}

/// MCP requires the root of an input schema to be an object schema.
pub(crate) fn normalize_schema(schema: Value) -> Map<String, Value> {
    let mut object = match schema {
        Value::Object(object) => object,
        _ => Map::new(),
    };
    object
        .entry("type")
        .or_insert_with(|| Value::String("object".into()));
    object
}

/// Tool names follow the MCP convention: 1 to 64 characters of `A-Z a-z 0-9 _ - .`
pub(crate) fn validate_name(name: &str) -> crate::Result<()> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if valid {
        Ok(())
    } else {
        Err(crate::Error::invalid(format!(
            "invalid tool name {name:?}: use 1 to 64 characters of A-Z, a-z, 0-9, '_', '-' or '.'"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Deserialize, JsonSchema)]
    #[allow(dead_code)]
    struct Args {
        /// Free text to search for.
        query: String,
        limit: Option<u32>,
    }

    #[test]
    fn derived_schema_is_a_compact_object_schema() {
        let schema = schema_for::<Args>();
        assert_eq!(schema["type"], "object");
        assert!(schema.get("$schema").is_none());
        assert!(schema.get("title").is_none());
        assert_eq!(schema["required"], json!(["query"]));
        assert_eq!(
            schema["properties"]["query"]["description"],
            "Free text to search for."
        );
    }

    #[test]
    fn raw_value_schema_becomes_an_object_schema() {
        assert_eq!(
            Value::Object(schema_for::<Value>()),
            json!({"type": "object"})
        );
        assert_eq!(
            Value::Object(normalize_schema(json!({"properties": {}}))),
            json!({"type": "object", "properties": {}})
        );
    }

    #[test]
    fn tool_names_are_validated() {
        assert!(validate_name("search_logs").is_ok());
        assert!(validate_name("jobs.list-v2").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name("has space").is_err());
        assert!(validate_name(&"x".repeat(65)).is_err());
    }

    #[test]
    fn std_errors_convert_into_tool_errors() {
        fn parse(input: &str) -> Result<u32, ToolError> {
            Ok(input.parse::<u32>()?)
        }
        assert_eq!(parse("7"), Ok(7));
        assert!(parse("x").unwrap_err().message().contains("invalid digit"));
    }
}
