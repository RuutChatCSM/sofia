use serde::Deserialize;
use serde::Serialize;
use sofia_exec_server::GetMetadataOptions;
use sofia_exec_server::ReadFileOptions;
use sofia_protocol::dynamic_tools::DynamicToolCallOutputContentItem as DynamicToolOutputContentItem;
use sofia_protocol::items::DynamicToolCallItem;
use sofia_protocol::items::DynamicToolCallStatus;
use sofia_protocol::items::TurnItem;
use sofia_protocol::models::FunctionCallOutputContentItem;
use sofia_utils_image::data_url_from_bytes;
use std::path::Path;
use std::time::Instant;

use crate::function_tool::FunctionCallError;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::handlers::parse_arguments;
use crate::tools::handlers::present_spec::PRESENT_TOOL_NAME;
use crate::tools::handlers::present_spec::create_present_tool;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use crate::turn_timing::now_unix_timestamp_ms;
use sofia_tools::ToolName;
use sofia_tools::ToolSpec;

pub struct PresentHandler;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PresentArgs {
    paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    caption: Option<String>,
}

impl ToolExecutor<ToolInvocation> for PresentHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain(PRESENT_TOOL_NAME)
    }

    fn spec(&self) -> ToolSpec {
        create_present_tool()
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        true
    }

    fn handle<'a>(&'a self, invocation: ToolInvocation) -> sofia_tools::ToolExecutorFuture<'a>
    where
        ToolInvocation: 'a,
    {
        Box::pin(self.handle_call(invocation))
    }
}

impl PresentHandler {
    async fn handle_call(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Box<dyn crate::tools::context::ToolOutput>, FunctionCallError> {
        let ToolInvocation {
            session,
            turn,
            step_context,
            payload,
            call_id,
            ..
        } = invocation;

        let arguments = match payload {
            ToolPayload::Function { arguments } => arguments,
            _ => {
                return Err(FunctionCallError::RespondToModel(format!(
                    "{PRESENT_TOOL_NAME} handler received unsupported payload"
                )));
            }
        };

        let args: PresentArgs = parse_arguments(&arguments)?;
        let arguments_value = serde_json::to_value(&args).map_err(|err| {
            FunctionCallError::RespondToModel(format!(
                "failed to serialize {PRESENT_TOOL_NAME} arguments: {err}"
            ))
        })?;
        let PresentArgs { paths, .. } = args;

        let started_at = Instant::now();
        turn.turn_timing_state
            .record_item_started(call_id.clone(), now_unix_timestamp_ms())
            .await;

        let mut presented_paths = Vec::new();
        let mut failures = Vec::new();
        let mut image_urls = Vec::new();
        let mut setup_error = None;

        if paths.is_empty() {
            setup_error = Some(format!(
                "`{PRESENT_TOOL_NAME}.paths` must contain at least one file path"
            ));
        } else if let Some(turn_environment) = step_context.environments.primary() {
            let sandbox = turn_environment.sandbox_context(/*additional_permissions*/ None);
            let fs = turn_environment.environment.get_filesystem();
            let cwd = turn_environment.cwd();

            for path in &paths {
                let path_uri = match cwd.join(path) {
                    Ok(path_uri) => path_uri,
                    Err(err) => {
                        failures.push(format!(
                            "- {path}: unable to resolve path against environment cwd `{cwd}`: {err}"
                        ));
                        continue;
                    }
                };
                let model_visible_path = path_uri.inferred_native_path_string();
                let metadata = match fs
                    .get_metadata(&path_uri, GetMetadataOptions::default(), Some(&sandbox))
                    .await
                {
                    Ok(metadata) => metadata,
                    Err(error) => {
                        failures.push(format!(
                            "- {path}: unable to locate file at `{model_visible_path}`: {error}"
                        ));
                        continue;
                    }
                };
                if !metadata.is_file {
                    failures.push(format!(
                        "- {path}: path `{model_visible_path}` is not a file"
                    ));
                    continue;
                }
                let file_bytes = match fs
                    .read_file(&path_uri, ReadFileOptions::default(), Some(&sandbox))
                    .await
                {
                    Ok(file_bytes) => file_bytes,
                    Err(error) => {
                        failures.push(format!(
                            "- {path}: unable to read file at `{model_visible_path}`: {error}"
                        ));
                        continue;
                    }
                };

                let is_image = path_uri
                    .basename()
                    .and_then(|name| {
                        Path::new(&name)
                            .extension()
                            .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
                    })
                    .is_some_and(|extension| {
                        matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp")
                    });
                if is_image {
                    if image::load_from_memory(&file_bytes).is_err() {
                        failures.push(format!(
                            "- {path}: unable to process image: invalid or unsupported image data"
                        ));
                        continue;
                    }
                    // A real image type: clients recognise `data:image/...` URLs,
                    // and an octet-stream URL would never render.
                    let mime = image::guess_format(&file_bytes)
                        .map(|format| format.to_mime_type())
                        .unwrap_or("application/octet-stream");
                    image_urls.push(data_url_from_bytes(mime, &file_bytes));
                }
                presented_paths.push(path.as_str());
            }
        } else {
            setup_error = Some(format!(
                "{PRESENT_TOOL_NAME} is unavailable in this session"
            ));
        }

        if presented_paths.is_empty() {
            let result_text = match setup_error {
                Some(error) => error,
                None => {
                    let mut lines = vec![
                        "No files were presented.".to_string(),
                        "Failed:".to_string(),
                    ];
                    lines.extend(failures);
                    lines.join("\n")
                }
            };
            session
                .emit_turn_item_completed(
                    turn.as_ref(),
                    TurnItem::DynamicToolCall(DynamicToolCallItem {
                        id: call_id,
                        namespace: None,
                        tool: PRESENT_TOOL_NAME.to_string(),
                        arguments: arguments_value,
                        status: DynamicToolCallStatus::Failed,
                        content_items: Some(vec![DynamicToolOutputContentItem::InputText {
                            text: result_text.clone(),
                        }]),
                        success: Some(false),
                        error: Some(result_text.clone()),
                        duration: Some(started_at.elapsed()),
                    }),
                )
                .await;
            return Err(FunctionCallError::RespondToModel(result_text));
        }

        let mut result_lines = vec!["Presented:".to_string()];
        result_lines.extend(presented_paths.into_iter().map(|path| format!("- {path}")));
        if !failures.is_empty() {
            result_lines.push(String::new());
            result_lines.push("Failed:".to_string());
            result_lines.extend(failures);
        }
        let result_text = result_lines.join("\n");

        let mut dynamic_content = Vec::with_capacity(1 + image_urls.len());
        dynamic_content.push(DynamicToolOutputContentItem::InputText {
            text: result_text.clone(),
        });
        dynamic_content.extend(
            image_urls
                .iter()
                .cloned()
                .map(|image_url| DynamicToolOutputContentItem::InputImage { image_url }),
        );
        session
            .emit_turn_item_completed(
                turn.as_ref(),
                TurnItem::DynamicToolCall(DynamicToolCallItem {
                    id: call_id,
                    namespace: None,
                    tool: PRESENT_TOOL_NAME.to_string(),
                    arguments: arguments_value,
                    status: DynamicToolCallStatus::Completed,
                    content_items: Some(dynamic_content),
                    success: Some(true),
                    error: None,
                    duration: Some(started_at.elapsed()),
                }),
            )
            .await;

        // The images are for the user. The model chose them and has seen them
        // already; sending them back would only spend context.
        Ok(boxed_tool_output(FunctionToolOutput::from_content(
            vec![FunctionCallOutputContentItem::InputText { text: result_text }],
            /*success*/ Some(true),
        )))
    }
}

impl CoreToolRuntime for PresentHandler {
    fn is_builtin_control_tool(&self) -> bool {
        true
    }
}

#[cfg(test)]
#[path = "present_tests.rs"]
mod tests;
