use sofia_tools::JsonSchema;
use sofia_tools::ResponsesApiTool;
use sofia_tools::ToolSpec;
use std::collections::BTreeMap;

pub(crate) const PRESENT_TOOL_NAME: &str = "present";

pub fn create_present_tool() -> ToolSpec {
    let mut paths = JsonSchema::array(
        JsonSchema::string(Some(
            "Path to a file in the workspace. Absolute paths or paths relative to the turn's cwd are accepted."
                .to_string(),
        )),
        Some(
            "Files to show the user. Supported images are displayed inline; other files are listed by path."
                .to_string(),
        ),
    );
    paths.min_items = Some(1);
    let properties = BTreeMap::from([
        ("paths".to_string(), paths),
        (
            "caption".to_string(),
            JsonSchema::string(Some(
                "Optional short caption describing what is being presented.".to_string(),
            )),
        ),
    ]);

    ToolSpec::Function(ResponsesApiTool {
        name: PRESENT_TOOL_NAME.to_string(),
        description: "Show the user files or images that are results or proof of your work, such as a created document, a screenshot of the finished page, or a chart. Use it once you have something worth showing, not for files you only read or for screenshots taken to check your own progress."
            .to_string(),
        strict: false,
        defer_loading: None,
        parameters: JsonSchema::object(
            properties,
            Some(vec!["paths".to_string()]),
            /*additional_properties*/ Some(false.into()),
        ),
        output_schema: None,
    })
}
