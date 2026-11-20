use super::*;

const UUID: &str = "00000000-0000-0000-0000-000000000001";
const MAX_DECIMAL: &str = "18446744073709551615";

fn named(value: Value) -> Params {
    Params::Map(value.as_object().unwrap().clone())
}

fn invalid<T: serde::de::DeserializeOwned>(value: Value) {
    assert!(
        matches!(parse::<T>(named(value)), Err(error) if error.code == ErrorCode::InvalidParams)
    );
}

#[test]
fn history_params_preserve_optional_limit_and_strict_position() {
    let base = json!({
        "subscription_id": MAX_DECIMAL, "request_id": "read", "branch_id": UUID,
        "position": {"kind":"before", "turn_id":UUID},
    });
    let p = parse::<HistoryParams>(named(base.clone())).unwrap();
    assert_eq!(revision(&p.subscription_id).unwrap(), u64::MAX);
    assert_eq!(p.limit.unwrap_or_default().get(), ash_app::HISTORY_LIMIT);
    assert!(matches!(
        p.position,
        ash_app::HistoryPosition::Before { .. }
    ));

    let mut value = base.clone();
    value["limit"] = Value::Null;
    assert!(parse::<HistoryParams>(named(value))
        .unwrap()
        .limit
        .is_none());
    for limit in [json!(0), json!(21), json!("2")] {
        let mut value = base.clone();
        value["limit"] = limit;
        invalid::<HistoryParams>(value);
    }
    let mut value = base.clone();
    value["position"]["unexpected"] = json!(true);
    invalid::<HistoryParams>(value);
    let mut value = base;
    value["unexpected"] = json!(true);
    invalid::<HistoryParams>(value);
}

#[test]
fn queue_order_is_a_decimal_string_and_accepts_missing_or_null() {
    let mut value = json!({"subscription_id":"1", "request_id":"read", "branch_id":UUID});
    assert!(parse::<QueueParams>(named(value.clone()))
        .unwrap()
        .after
        .is_none());
    value["after"] = Value::Null;
    assert!(parse::<QueueParams>(named(value.clone()))
        .unwrap()
        .after
        .is_none());
    value["after"] = json!(MAX_DECIMAL);
    let p = parse::<QueueParams>(named(value.clone())).unwrap();
    assert_eq!(revision(&p.after.unwrap()).unwrap(), u64::MAX);
    value["after"] = json!(1);
    invalid::<QueueParams>(value);
}

#[test]
fn group_items_params_decode_the_app_cursor_and_reject_unknown_group_fields() {
    let cursor = json!({"turn_id":UUID, "item_id":UUID, "position":7});
    let mut value = json!({
        "subscription_id":"1", "request_id":"read", "session_id":UUID, "turn_id":UUID,
        "group":{"start":cursor, "end":cursor},
        "position":{"kind":"anchor", "cursor":cursor},
    });
    let p = parse::<GroupItemsParams>(named(value.clone())).unwrap();
    assert_eq!(
        p.position,
        ash_app::ItemPosition::Anchor {
            cursor: p.group.start
        }
    );
    value["group"]["unexpected"] = json!(true);
    invalid::<GroupItemsParams>(value);
}
