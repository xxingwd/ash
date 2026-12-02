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
        "session_id": UUID, "branch_id": UUID,
        "position": {"kind":"before", "turn_id":UUID},
    });
    let p = parse::<HistoryParams>(named(base.clone())).unwrap();
    assert_eq!(p.session_id.to_string(), UUID);
    let mut observed = base.clone();
    observed["subscription_id"] = json!(MAX_DECIMAL);
    observed["request_id"] = json!("read");
    invalid::<HistoryParams>(observed);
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
    let mut value = json!({"session_id":UUID, "branch_id":UUID});
    let mut observed = value.clone();
    observed["subscription_id"] = json!("1");
    observed["request_id"] = json!("read");
    invalid::<QueueParams>(observed);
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
fn item_detail_requires_a_branch_and_rejects_observation_read_fields() {
    let mut value =
        json!({"observed_session_id":UUID,"session_id":UUID,"branch_id":UUID,"item_id":UUID});
    assert_eq!(
        parse::<ItemDetailParams>(named(value.clone()))
            .unwrap()
            .branch_id
            .to_string(),
        UUID
    );
    for field in ["subscription_id", "request_id"] {
        let mut legacy = value.clone();
        legacy[field] = json!("1");
        invalid::<ItemDetailParams>(legacy);
    }
    value.as_object_mut().unwrap().remove("branch_id");
    invalid::<ItemDetailParams>(value);
}

#[test]
fn group_items_params_decode_the_app_cursor_and_reject_unknown_group_fields() {
    let cursor = json!({"turn_id":UUID, "item_id":UUID, "position":7});
    let mut value = json!({
        "observed_session_id":UUID, "branch_id":UUID, "session_id":UUID, "turn_id":UUID,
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

#[test]
fn timeline_and_group_reject_obsolete_read_fields_and_require_ownership() {
    let cursor = json!({"turn_id":UUID,"item_id":UUID,"position":7});
    let timeline = json!({"observed_session_id":UUID,"branch_id":UUID,"session_id":UUID,"turn_id":UUID,"position":{"kind":"latest"}});
    assert!(parse::<TimelineParams>(named(timeline.clone())).is_ok());
    let mut group = timeline.clone();
    group["group"] = json!({"start":cursor,"end":cursor});
    assert!(parse::<GroupItemsParams>(named(group.clone())).is_ok());
    for field in ["subscription_id", "request_id"] {
        let mut old = timeline.clone();
        old[field] = json!("1");
        invalid::<TimelineParams>(old);
        let mut old = group.clone();
        old[field] = json!("1");
        invalid::<GroupItemsParams>(old);
    }
    for field in ["observed_session_id", "branch_id"] {
        let mut old = timeline.clone();
        old.as_object_mut().unwrap().remove(field);
        invalid::<TimelineParams>(old);
        let mut old = group.clone();
        old.as_object_mut().unwrap().remove(field);
        invalid::<GroupItemsParams>(old);
    }
}
