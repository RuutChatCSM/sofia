use super::*;
use crate::config::PermissionProfileSnapshot;
use crate::environment_selection::TurnEnvironmentState;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::tests::make_session_and_context_with_rx;
use crate::session::turn_context::TurnContext;
use crate::session::turn_context::TurnEnvironment;
use crate::tools::context::ToolCallSource;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;
use crate::turn_diff_tracker::TurnDiffTracker;
use core_test_support::TempDirExt;
use image::ImageBuffer;
use image::ImageFormat;
use image::Rgba;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use sofia_protocol::dynamic_tools::DynamicToolCallOutputContentItem;
use sofia_protocol::items::DynamicToolCallItem;
use sofia_protocol::items::DynamicToolCallStatus;
use sofia_protocol::items::TurnItem;
use sofia_protocol::models::FunctionCallOutputBody;
use sofia_protocol::models::FunctionCallOutputPayload;
use sofia_protocol::models::PermissionProfile;
use sofia_protocol::models::ResponseInputItem;
use sofia_protocol::protocol::Event;
use sofia_protocol::protocol::EventMsg;
use sofia_tools::ToolName;
use sofia_utils_absolute_path::AbsolutePathBuf;
use sofia_utils_image::data_url_from_bytes;
use sofia_utils_path_uri::PathUri;
use std::io::Cursor;
use std::sync::Arc;
use tokio::sync::Mutex;

fn configure_primary_environment(turn: &mut TurnContext, cwd: AbsolutePathBuf) {
    let mut current = turn
        .environments
        .turn_environments()
        .next()
        .cloned()
        .expect("default local turn environment");
    current.config_mut().workspace_roots.clear();
    let mut selection = current.selection;
    selection.cwd = PathUri::from_abs_path(&cwd);
    selection.workspace_roots.clear();
    turn.environments.environments[0] = TurnEnvironmentState::Ready(TurnEnvironment::new(
        selection,
        current.config_origin,
        current.environment,
        current.shell,
    ));
    let TurnEnvironmentState::Ready(environment) = &mut turn.environments.environments[0] else {
        panic!("primary environment should be ready");
    };
    environment.config_mut().permission_profile =
        PermissionProfileSnapshot::legacy(PermissionProfile::Disabled);
}

fn tiny_png() -> Vec<u8> {
    let image = ImageBuffer::from_pixel(
        /*width*/ 1,
        /*height*/ 1,
        Rgba([255u8, 0, 0, 255]),
    );
    let mut bytes = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .expect("encode test image");
    bytes
}

fn present_invocation(
    session: Arc<Session>,
    turn: Arc<TurnContext>,
    arguments: Value,
) -> ToolInvocation {
    ToolInvocation {
        session,
        step_context: StepContext::for_test(Arc::clone(&turn)),
        turn,
        cancellation_token: tokio_util::sync::CancellationToken::new(),
        tracker: Arc::new(Mutex::new(TurnDiffTracker::new())),
        call_id: "call-present".to_string(),
        tool_name: ToolName::plain(PRESENT_TOOL_NAME),
        source: ToolCallSource::Direct,
        payload: ToolPayload::Function {
            arguments: arguments.to_string(),
        },
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn presents_images_as_image_content_and_lists_paths() {
    let (session, mut turn, events) = make_session_and_context_with_rx().await;
    let dir = tempfile::tempdir().expect("create present temp dir");
    let cwd = dir.abs();
    configure_primary_environment(
        Arc::get_mut(&mut turn).expect("turn context should be uniquely owned"),
        cwd.clone(),
    );

    let image_bytes = tiny_png();
    let image_path = cwd.join("chart.png");
    let report_path = cwd.join("report.pdf");
    std::fs::write(image_path.as_path(), &image_bytes).expect("write chart image");
    std::fs::write(report_path.as_path(), b"quarterly report").expect("write report");

    let report_path_string = PathUri::from_abs_path(&report_path).inferred_native_path_string();
    let args = json!({
        "paths": ["chart.png", report_path_string],
        "caption": "Finished output",
    });

    let output = PresentHandler
        .handle(present_invocation(
            Arc::clone(&session),
            Arc::clone(&turn),
            args.clone(),
        ))
        .await
        .expect("present call should succeed");

    let expected_text = format!("Presented:\n- chart.png\n- {report_path_string}");
    // A real image type, so clients render it.
    let expected_image_url = data_url_from_bytes("image/png", &image_bytes);
    assert_eq!(output.log_output(), expected_text);
    assert_eq!(
        output.to_response_item(
            "call-present",
            &ToolPayload::Function {
                arguments: args.to_string(),
            },
        ),
        ResponseInputItem::FunctionCallOutput {
            call_id: "call-present".to_string(),
            output: FunctionCallOutputPayload {
                // The model gets the confirmation only; the images are for the user.
                body: FunctionCallOutputBody::Text(expected_text.clone()),
                success: Some(true),
            },
        }
    );

    let event = events.recv().await.expect("item completed event");
    assert_only_legacy_companion(&events);
    let EventMsg::ItemCompleted(event) = event.msg else {
        panic!("expected item completed event");
    };
    assert!(event.started_at_ms.is_some());
    let TurnItem::DynamicToolCall(mut item) = event.item else {
        panic!("expected dynamic tool call item");
    };
    assert!(item.duration.is_some());
    item.duration = None;
    assert_eq!(
        item,
        DynamicToolCallItem {
            id: "call-present".to_string(),
            namespace: None,
            tool: PRESENT_TOOL_NAME.to_string(),
            arguments: args,
            status: DynamicToolCallStatus::Completed,
            content_items: Some(vec![
                DynamicToolCallOutputContentItem::InputText {
                    text: expected_text,
                },
                DynamicToolCallOutputContentItem::InputImage {
                    image_url: expected_image_url,
                },
            ]),
            success: Some(true),
            error: None,
            duration: None,
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_missing_and_invalid_paths_while_presenting_valid_files() {
    let (session, mut turn, events) = make_session_and_context_with_rx().await;
    let dir = tempfile::tempdir().expect("create present temp dir");
    let cwd = dir.abs();
    configure_primary_environment(
        Arc::get_mut(&mut turn).expect("turn context should be uniquely owned"),
        cwd.clone(),
    );

    let report_path = cwd.join("report.pdf");
    let broken_image_path = cwd.join("broken.png");
    std::fs::write(report_path.as_path(), b"quarterly report").expect("write report");
    std::fs::write(broken_image_path.as_path(), b"not an image").expect("write invalid image");

    let args = json!({
        "paths": ["report.pdf", "missing.png", "broken.png"],
    });

    let output = PresentHandler
        .handle(present_invocation(
            Arc::clone(&session),
            Arc::clone(&turn),
            args.clone(),
        ))
        .await
        .expect("present call should succeed when at least one path is valid");

    let result_text = output.log_output();
    assert!(
        result_text.starts_with(
            "Presented:\n- report.pdf\n\nFailed:\n- missing.png: unable to locate file at `"
        ),
        "unexpected result text: {result_text}"
    );
    assert!(
        result_text
            .contains("\n- broken.png: unable to process image: invalid or unsupported image data"),
        "unexpected result text: {result_text}"
    );
    assert_eq!(
        output.to_response_item(
            "call-present",
            &ToolPayload::Function {
                arguments: args.to_string(),
            },
        ),
        ResponseInputItem::FunctionCallOutput {
            call_id: "call-present".to_string(),
            output: FunctionCallOutputPayload {
                body: FunctionCallOutputBody::Text(result_text.clone()),
                success: Some(true),
            },
        }
    );

    let EventMsg::ItemCompleted(event) = events.recv().await.expect("item completed event").msg
    else {
        panic!("expected item completed event");
    };
    let TurnItem::DynamicToolCall(mut item) = event.item else {
        panic!("expected dynamic tool call item");
    };
    assert!(item.duration.is_some());
    item.duration = None;
    assert_eq!(
        item,
        DynamicToolCallItem {
            id: "call-present".to_string(),
            namespace: None,
            tool: PRESENT_TOOL_NAME.to_string(),
            arguments: args,
            status: DynamicToolCallStatus::Completed,
            content_items: Some(vec![DynamicToolCallOutputContentItem::InputText {
                text: result_text,
            }]),
            success: Some(true),
            error: None,
            duration: None,
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn fails_when_no_valid_paths_can_be_presented() {
    let (session, mut turn, events) = make_session_and_context_with_rx().await;
    let dir = tempfile::tempdir().expect("create present temp dir");
    let cwd = dir.abs();
    configure_primary_environment(
        Arc::get_mut(&mut turn).expect("turn context should be uniquely owned"),
        cwd,
    );

    let args = json!({
        "paths": ["missing.png", "missing.pdf"],
    });

    let result = PresentHandler
        .handle(present_invocation(
            Arc::clone(&session),
            Arc::clone(&turn),
            args.clone(),
        ))
        .await;

    let Err(FunctionCallError::RespondToModel(message)) = result else {
        panic!("expected present call to fail");
    };
    assert!(
        message.starts_with(
            "No files were presented.\nFailed:\n- missing.png: unable to locate file at `"
        ),
        "unexpected failure message: {message}"
    );
    assert!(
        message.contains("\n- missing.pdf: unable to locate file at `"),
        "unexpected failure message: {message}"
    );

    let EventMsg::ItemCompleted(event) = events.recv().await.expect("item completed event").msg
    else {
        panic!("expected item completed event");
    };
    let TurnItem::DynamicToolCall(mut item) = event.item else {
        panic!("expected dynamic tool call item");
    };
    assert!(item.duration.is_some());
    item.duration = None;
    assert_eq!(
        item,
        DynamicToolCallItem {
            id: "call-present".to_string(),
            namespace: None,
            tool: PRESENT_TOOL_NAME.to_string(),
            arguments: args,
            status: DynamicToolCallStatus::Failed,
            content_items: Some(vec![DynamicToolCallOutputContentItem::InputText {
                text: message.clone(),
            }]),
            success: Some(false),
            error: Some(message),
            duration: None,
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn fails_when_paths_is_empty() {
    let (session, mut turn, events) = make_session_and_context_with_rx().await;
    let dir = tempfile::tempdir().expect("create present temp dir");
    let cwd = dir.abs();
    configure_primary_environment(
        Arc::get_mut(&mut turn).expect("turn context should be uniquely owned"),
        cwd,
    );

    let args = json!({ "paths": [] });

    let result = PresentHandler
        .handle(present_invocation(
            Arc::clone(&session),
            Arc::clone(&turn),
            args.clone(),
        ))
        .await;

    let Err(FunctionCallError::RespondToModel(message)) = result else {
        panic!("expected empty present call to fail");
    };
    assert_eq!(
        message,
        "`present.paths` must contain at least one file path"
    );

    let EventMsg::ItemCompleted(event) = events.recv().await.expect("item completed event").msg
    else {
        panic!("expected item completed event");
    };
    let TurnItem::DynamicToolCall(mut item) = event.item else {
        panic!("expected dynamic tool call item");
    };
    assert!(item.duration.is_some());
    item.duration = None;
    assert_eq!(
        item,
        DynamicToolCallItem {
            id: "call-present".to_string(),
            namespace: None,
            tool: PRESENT_TOOL_NAME.to_string(),
            arguments: args,
            status: DynamicToolCallStatus::Failed,
            content_items: Some(vec![DynamicToolCallOutputContentItem::InputText {
                text: message.clone(),
            }]),
            success: Some(false),
            error: Some(message),
            duration: None,
        }
    );
}

/// A completed dynamic tool item is mirrored as the legacy
/// `DynamicToolCallResponse` event for older clients; nothing else may follow.
fn assert_only_legacy_companion(events: &async_channel::Receiver<Event>) {
    while let Ok(extra) = events.try_recv() {
        assert!(
            matches!(extra.msg, EventMsg::DynamicToolCallResponse(_)),
            "present should emit only its completed item (and the legacy response mirror); got {:?}",
            extra.msg
        );
    }
}

