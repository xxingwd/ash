use super::{AGENT_OUTPUT_TAIL_BYTES, AGENT_OUTPUT_TRUNCATION_NOTICE, MAX_AGENT_OUTPUT_BYTES};
use ash_core::{ToolError, ToolOutput};

pub(crate) fn limit_tool_result(
    result: Result<ToolOutput, ToolError>,
) -> Result<ToolOutput, ToolError> {
    match result {
        Ok(mut output) => {
            if output.format == ash_core::ToolOutputFormat::Json
                && (output.text.len() > MAX_AGENT_OUTPUT_BYTES || !output.attachments.is_empty())
            {
                return Err(ToolError::Execution(
                    "structured output must fit the text budget and contain no attachments".into(),
                ));
            }
            limit_tool_text(&mut output);
            Ok(output)
        }
        Err(ToolError::Execution(output)) => Err(ToolError::Execution(limit_tool_output(output))),
        Err(ToolError::CommandFailed { status, output }) => Err(ToolError::CommandFailed {
            status,
            output: limit_tool_output(output),
        }),
        Err(error) => Err(error),
    }
}

fn limit_tool_output(output: String) -> String {
    let mut output = ToolOutput::from(output);
    limit_tool_text(&mut output);
    output.text
}

fn limit_tool_text(output: &mut ToolOutput) {
    let total_bytes = output.text.len()
        + output
            .attachments
            .iter()
            .filter_map(|content| match content {
                ash_core::Content::Text(text) => Some(text.len()),
                ash_core::Content::Image { .. } => None,
            })
            .sum::<usize>();
    if total_bytes <= MAX_AGENT_OUTPUT_BYTES {
        return;
    }
    let head_bytes =
        MAX_AGENT_OUTPUT_BYTES - AGENT_OUTPUT_TRUNCATION_NOTICE.len() - AGENT_OUTPUT_TAIL_BYTES;
    let tail_offset = total_bytes - AGENT_OUTPUT_TAIL_BYTES;
    let mut notice = Some(AGENT_OUTPUT_TRUNCATION_NOTICE);
    let mut offset = 0;
    // Keep global text windows without moving images or concatenating the original blocks.
    for text in std::iter::once(&mut output.text).chain(output.attachments.iter_mut().filter_map(
        |content| match content {
            ash_core::Content::Text(text) => Some(text),
            ash_core::Content::Image { .. } => None,
        },
    )) {
        let mut head_end = head_bytes.saturating_sub(offset).min(text.len());
        let mut tail_start = tail_offset.saturating_sub(offset).min(text.len());
        offset += text.len();
        while !text.is_char_boundary(head_end) {
            head_end -= 1;
        }
        while !text.is_char_boundary(tail_start) {
            tail_start += 1;
        }
        if head_end < tail_start {
            *text = format!(
                "{}{}{}",
                &text[..head_end],
                notice.take().unwrap_or_default(),
                &text[tail_start..]
            );
        }
    }
}
