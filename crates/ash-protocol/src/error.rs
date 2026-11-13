//! Provider error classification belongs at the HTTP/SSE translation boundary.
use ash_core::ProtocolError;
use serde_json::Value;

pub(super) fn normalize_error(error: ProtocolError) -> ProtocolError {
    match error {
        ProtocolError::Upstream {
            status: 400 | 413 | 422,
            message,
        }
        | ProtocolError::InvalidRequest(message)
            if is_context_limit_message(&message) =>
        {
            ProtocolError::ContextLimit { message }
        }
        error => error,
    }
}

/// Unknown decoder failures are not context errors just because their text
/// mentions a limit. Explicit provider codes or request-error categories are
/// needed before applying the compatible message heuristics.
pub(super) fn provider_context_limit(error: &Value) -> Option<ProtocolError> {
    let codes = [error["code"].as_str(), error["type"].as_str()];
    let explicit = codes.into_iter().flatten().any(|code| {
        code.eq_ignore_ascii_case("context_length_exceeded")
            || code.eq_ignore_ascii_case("prompt_too_long")
    });
    let request_error = codes
        .into_iter()
        .flatten()
        .any(|code| code == "invalid_request_error");
    let message = error["message"].as_str();
    (explicit || (request_error && message.is_some_and(is_context_limit_message))).then(|| {
        ProtocolError::ContextLimit {
            message: message.map_or_else(|| error.to_string(), str::to_owned),
        }
    })
}

fn is_context_limit_message(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "context_length_exceeded",
        "maximum context length",
        "prompt_too_long",
        "prompt is too long",
        "input tokens exceed",
        "too many tokens",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_supported_request_error_messages_and_preserves_details() {
        for message in [
            "context_length_exceeded",
            "Maximum context length is 8192",
            "prompt_too_long",
            "Prompt is too long",
            "Input tokens exceed the configured limit",
            "Too many tokens",
        ] {
            for error in [
                ProtocolError::InvalidRequest(message.into()),
                ProtocolError::Upstream {
                    status: 400,
                    message: message.into(),
                },
                ProtocolError::Upstream {
                    status: 413,
                    message: message.into(),
                },
                ProtocolError::Upstream {
                    status: 422,
                    message: message.into(),
                },
            ] {
                assert!(
                    matches!(normalize_error(error), ProtocolError::ContextLimit { message: detail } if detail == message)
                );
            }
        }
    }

    #[test]
    fn unrelated_status_and_generic_payload_limits_keep_their_category() {
        for error in [
            ProtocolError::Upstream {
                status: 413,
                message: "image payload too large".into(),
            },
            ProtocolError::Upstream {
                status: 500,
                message: "too many tokens".into(),
            },
            ProtocolError::InvalidResponse("context_length_exceeded".into()),
            ProtocolError::RateLimited {
                message: "too many tokens per minute".into(),
            },
            ProtocolError::Auth {
                message: "maximum context length".into(),
            },
        ] {
            assert!(!matches!(
                normalize_error(error),
                ProtocolError::ContextLimit { .. }
            ));
        }
    }

    #[test]
    fn structured_stream_errors_require_a_context_code_or_request_category() {
        for error in [
            json!({"code": "context_length_exceeded", "message": "input rejected"}),
            json!({"type": "prompt_too_long", "message": "input rejected"}),
            json!({"type": "invalid_request_error", "message": "prompt is too long"}),
        ] {
            assert!(matches!(
                provider_context_limit(&error),
                Some(ProtocolError::ContextLimit { .. })
            ));
        }
        for error in [
            json!({"code": "new_error", "message": "prompt is too long"}),
            json!({"type": "request_too_large", "message": "image payload too large"}),
            json!({"message": "context_length_exceeded"}),
        ] {
            assert!(provider_context_limit(&error).is_none());
        }
    }
}
