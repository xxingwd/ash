use std::{sync::Arc, time::Duration};

use ash_core::{AshError, Input, ModelClient, ModelContext, ModelEvent, ModelId, ModelRequest};
use futures::StreamExt;

const MAX_TITLE_CHARS: usize = 36;
const MAX_PROMPT_CHARS: usize = 960;
const TITLE_TIMEOUT: Duration = Duration::from_secs(30);

/// A separate, tool-free request: no conversation mutation, skills or retries.
pub(crate) async fn generate(
    client: &dyn ModelClient,
    model: ModelId,
    prompt: &str,
) -> Result<String, AshError> {
    let request = ModelRequest {
        model,
        system: Some(format!(
            "Generate a concise, single-line task title of at most {MAX_TITLE_CHARS} characters \
             and under five words where possible. Start with an imperative verb. Write in the \
             user's language. Preserve ticket references and code terms. Return only the title, \
             without quotes, markdown or trailing punctuation. Do not answer or execute the request."
        )),
        context: ModelContext::default().with_current(
            Arc::new(Input::user(
                prompt.chars().take(MAX_PROMPT_CHARS).collect::<String>(),
            )),
            Vec::new(),
        ),
        tools: Vec::new(),
        max_tokens: Some(256),
    };
    tokio::time::timeout(TITLE_TIMEOUT, async {
        let mut stream = client.stream(request)?;
        let mut text = String::new();
        while let Some(event) = stream.next().await {
            match event? {
                ModelEvent::Text(delta) => {
                    text.push_str(&delta);
                    if text.len() > 4096 {
                        break;
                    }
                }
                ModelEvent::ToolCall { .. } => {
                    return Err(AshError::Config(
                        "title response included a tool call".into(),
                    ));
                }
                ModelEvent::Stop(_) => break,
                ModelEvent::Reasoning(_) | ModelEvent::Usage { .. } => {}
            }
        }
        normalize_title(&text)
            .ok_or_else(|| AshError::Config("model returned an empty title".into()))
    })
    .await
    .map_err(|_| AshError::Config("title generation timed out".into()))?
}

pub(crate) fn normalize_title(title: &str) -> Option<String> {
    let title = title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(['\'', '"', '`'])
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_TITLE_CHARS)
        .collect::<String>();
    let title = title.trim();
    (!title.is_empty()).then(|| title.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ModelStream, ProtocolError, StopReason};

    struct Model {
        events: Vec<ModelEvent>,
    }
    impl ModelClient for Model {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            assert!(request.tools.is_empty());
            assert!(request.context.turns().is_empty());
            assert_eq!(request.model.as_str(), "configured-model");
            assert!(
                request.context.current().unwrap().0.text().chars().count() <= MAX_PROMPT_CHARS
            );
            Ok(Box::pin(futures::stream::iter(
                self.events.clone().into_iter().map(Ok),
            )))
        }
    }

    #[tokio::test]
    async fn accepts_tool_free_title_text_when_the_stream_settles() {
        let title = generate(
            &Model {
                events: vec![
                    ModelEvent::Text("  修复\n会话标题  ".into()),
                    ModelEvent::Stop(StopReason::EndTurn),
                ],
            },
            ModelId::new("configured-model"),
            &"中".repeat(2000),
        )
        .await
        .unwrap();
        assert_eq!(title, "修复 会话标题");

        for stop in [
            None,
            Some(StopReason::MaxTokens),
            Some(StopReason::Other("stop".into())),
        ] {
            let mut events = vec![ModelEvent::Text("修复标题".into())];
            events.extend(stop.map(ModelEvent::Stop));
            assert_eq!(
                generate(&Model { events }, ModelId::new("configured-model"), "input")
                    .await
                    .unwrap(),
                "修复标题"
            );
        }

        assert!(generate(
            &Model {
                events: vec![ModelEvent::Stop(StopReason::EndTurn)],
            },
            ModelId::new("configured-model"),
            "input"
        )
        .await
        .is_err());
        assert!(generate(
            &Model {
                events: vec![ModelEvent::ToolCall {
                    id: ash_core::ToolCallId::from_provider("call"),
                    name: "bash".into(),
                    arguments: serde_json::json!({}),
                }],
            },
            ModelId::new("configured-model"),
            "input"
        )
        .await
        .is_err());
        assert_eq!(
            normalize_title(&"中".repeat(100)).unwrap().chars().count(),
            36
        );
        assert_eq!(normalize_title(" \n\x07"), None);
    }
}
