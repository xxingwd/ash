//! The persisted result metadata is also the detail-read budget: image bytes are separate.
use ash_core::{Content, LineChanges, ToolOutput};
use serde::Serialize;

#[derive(Serialize)]
pub(crate) enum ResultMetadata<'a> {
    Ok(OutputMetadata<'a>),
    Err(&'a str),
}

#[derive(Serialize)]
pub(crate) struct OutputMetadata<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    changes: Option<LineChanges>,
    text: &'a str,
    attachments: Vec<ContentMetadata<'a>>,
}

#[derive(Serialize)]
enum ContentMetadata<'a> {
    Text(&'a str),
    Image {
        media_type: &'a str,
        data: &'static [u8],
    },
}

fn content(items: &[Content]) -> Vec<ContentMetadata<'_>> {
    items
        .iter()
        .map(|item| match item {
            Content::Text(text) => ContentMetadata::Text(text),
            Content::Image { media_type, .. } => ContentMetadata::Image {
                media_type,
                data: &[],
            },
        })
        .collect()
}

pub(crate) fn metadata(result: &Result<ToolOutput, String>) -> ResultMetadata<'_> {
    match result {
        Ok(output) => ResultMetadata::Ok(OutputMetadata {
            changes: output.changes,
            text: &output.text,
            attachments: content(&output.attachments),
        }),
        Err(error) => ResultMetadata::Err(error),
    }
}
