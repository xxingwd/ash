use super::*;

struct ReceiptFixture {
    c: Connection,
    root: Branch,
    trigger: Message,
    execution: Message,
    earlier: Message,
    target: Message,
    later: Message,
    queued: Message,
    prefix: Vec<Part>,
}

fn receipt_fixture() -> ReceiptFixture {
    let (mut c, root) = fixture();
    complete(&mut c, root.id, "shared answer");
    submit(&mut c, root.id, "A: start execution");
    let (trigger, execution) = claim(&mut c, root.id);
    let mut before = Part::text("before C");
    before.provider = Some(ProviderData {
        tools_hash: None,
        route: "route".into(),
        protocol: "anthropic".into(),
        model: "model".into(),
        data: json!({"signature": "original execution only"}),
    });
    let earlier = submit(&mut c, root.id, "C: earlier consumed input");
    promote_input(&mut c, root.id, earlier.id, execution.id).unwrap();
    let earlier_receipt = Part::new(PartBody::Received {
        input_ids: vec![earlier.id],
    });
    let prefix = vec![before, earlier_receipt.clone(), Part::text("before B")];
    let usage = Usage {
        input_tokens: 11,
        output_tokens: 17,
        generation_ms: 23,
    };
    confirm(
        &mut c,
        execution.id,
        prefix.clone(),
        usage,
        &[Consumption {
            input: earlier.id,
            part: earlier_receipt.id,
        }],
    )
    .unwrap();
    let target = submit(&mut c, root.id, "B: edit this input");
    let later = submit(&mut c, root.id, "D: later consumed input");
    promote_input(&mut c, root.id, target.id, execution.id).unwrap();
    promote_input(&mut c, root.id, later.id, execution.id).unwrap();
    let target_receipt = Part::new(PartBody::Received {
        input_ids: vec![target.id],
    });
    let later_receipt = Part::new(PartBody::Received {
        input_ids: vec![later.id],
    });
    confirm(
        &mut c,
        execution.id,
        vec![
            target_receipt.clone(),
            Part::text("after B"),
            later_receipt.clone(),
            Part::text("after D"),
        ],
        usage,
        &[
            Consumption {
                input: target.id,
                part: target_receipt.id,
            },
            Consumption {
                input: later.id,
                part: later_receipt.id,
            },
        ],
    )
    .unwrap();
    let execution = finish(
        &mut c,
        execution.id,
        MessageResult::Yielded,
        "2026-10-19T00:10:00.000000000Z".into(),
        usage,
    )
    .unwrap();
    complete(&mut c, root.id, "descendant after execution");
    let queued = submit(&mut c, root.id, "original branch queue only");
    let earlier = message(&c, earlier.id).unwrap();
    let target = message(&c, target.id).unwrap();
    let later = message(&c, later.id).unwrap();
    ReceiptFixture {
        c,
        root,
        trigger,
        execution,
        earlier,
        target,
        later,
        queued,
        prefix,
    }
}

fn session_messages(c: &Connection, session: SessionId) -> Vec<Message> {
    let headers = query(
        c,
        "SELECT * FROM messages WHERE session_id=?1 ORDER BY rowid",
        [session.to_string()],
        message_row,
    )
    .unwrap();
    load_parts(c, headers).unwrap()
}

#[test]
fn editing_consumed_input_keeps_only_its_execution_prefix_and_replays_without_reselection() {
    let ReceiptFixture {
        mut c,
        root,
        trigger,
        execution,
        earlier,
        target,
        later,
        queued,
        prefix,
    } = receipt_fixture();
    let original_branch = branch(&c, root.id).unwrap();
    let original_history = history(&c, root.id).unwrap();
    let originals = session_messages(&c, root.session_id);
    let expected_revision = revision(&c, root.session_id);
    let new_branch = BranchId::new();

    let (edited, draft) = edit(&mut c, target.id, new_branch, expected_revision).unwrap();

    assert_eq!(draft, target.input_content());
    let path = history(&c, edited.id).unwrap();
    let trigger_position = original_history
        .iter()
        .position(|message| message.id == trigger.id)
        .unwrap();
    assert_eq!(
        &path[..=trigger_position],
        &original_history[..=trigger_position]
    );
    assert_eq!(path.len(), trigger_position + 2);
    let materialized = path.last().unwrap();
    assert_ne!(materialized.id, execution.id);
    assert_eq!(materialized.branch_id, edited.id);
    assert_eq!(materialized.parent_id, Some(trigger.id));
    assert_eq!(materialized.parts.len(), prefix.len());
    for (copied, original) in materialized.parts.iter().zip(&prefix) {
        assert_eq!(copied.body, original.body);
        assert!(copied.provider.is_none());
        assert!(!execution.parts.iter().any(|part| part.id == copied.id));
    }
    assert!(!materialized.is_running());
    assert_eq!(materialized.result(), Some(&MessageResult::Preserved));
    assert!(matches!(
        materialized.execution(),
        Some(MessageExecution::Finished { started_at, finished_at, .. }) if started_at == finished_at
    ));
    assert!(matches!(
        execution.execution(),
        Some(MessageExecution::Finished { started_at, finished_at, .. }) if started_at != finished_at
    ));
    assert_eq!(materialized.usage(), Usage::default());
    assert_eq!(context(&c, edited.id).unwrap(), path);
    assert!(pending(&c, edited.id).unwrap().is_empty());
    assert_eq!(pending(&c, root.id).unwrap(), vec![queued]);
    assert_eq!(branch(&c, root.id).unwrap(), original_branch);
    assert_eq!(history(&c, root.id).unwrap(), original_history);
    assert_eq!(message(&c, earlier.id).unwrap(), earlier);
    assert_eq!(message(&c, target.id).unwrap(), target);
    assert_eq!(message(&c, later.id).unwrap(), later);
    assert_eq!(message(&c, execution.id).unwrap(), execution);
    assert_eq!(count(&c, "messages") as usize, originals.len() + 1);
    assert_eq!(
        &session_messages(&c, root.session_id)[..originals.len()],
        originals.as_slice()
    );
    assert_eq!(
        input_messages(&c, vec![earlier.id]).unwrap(),
        vec![earlier.clone()]
    );
    assert!(matches!(
        earlier.delivery(),
        Some(Delivery::Consumed { by }) if by.message_id == execution.id
    ));
    let view = public_message(&c, root.session_id, materialized.id).unwrap();
    assert_eq!(
        view.overview.user_receipts,
        vec![crate::UserReceipt {
            part_id: materialized.parts[1].id,
            position: 1,
            input_ids: vec![earlier.id],
        }]
    );

    let rev = revision(&c, root.session_id);
    select(&mut c, root.session_id, root.id, rev).unwrap();
    let selection = selected(&c, root.session_id).unwrap();
    let records = (
        count(&c, "branches"),
        count(&c, "messages"),
        count(&c, "message_parts"),
    );
    let (replayed, replayed_draft) =
        edit(&mut c, target.id, new_branch, expected_revision).unwrap();
    assert_eq!(replayed, edited);
    assert_eq!(replayed_draft, draft);
    assert_eq!(selected(&c, root.session_id).unwrap(), selection);
    assert_eq!(
        (
            count(&c, "branches"),
            count(&c, "messages"),
            count(&c, "message_parts"),
        ),
        records
    );
    assert_eq!(history(&c, edited.id).unwrap(), path);
}

#[test]
fn editing_does_not_decode_discarded_suffix_payloads() {
    let ReceiptFixture {
        mut c,
        root,
        execution,
        target,
        ..
    } = receipt_fixture();
    let suffix = execution.parts.last().unwrap();
    // Poison the private provider column: full-message loading would fail here.
    c.execute_batch("DROP TRIGGER message_part_update").unwrap();
    c.execute(
        "UPDATE message_parts SET provider='broken' WHERE id=?1",
        [suffix.id.to_string()],
    )
    .unwrap();
    assert!(message(&c, execution.id).is_err());
    let rev = revision(&c, root.session_id);

    let (edited, _) = edit(&mut c, target.id, BranchId::new(), rev).unwrap();

    assert_eq!(
        history(&c, edited.id).unwrap().last().unwrap().result(),
        Some(&MessageResult::Preserved)
    );
}

#[test]
fn editing_loads_prefix_images_without_reading_discarded_image_blobs() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "A");
    let (_, execution) = claim(&mut c, root.id);
    let image = Part::new(PartBody::Image {
        alt: None,
        media_type: "image/png".into(),
        data: vec![1, 2, 3].into(),
    });
    let tool = Part::new(PartBody::Tool {
        preview: Default::default(),
        call_id: ToolCallId::new(),
        name: "image_tool".into(),
        progress: ToolProgress::Finished {
            input: json!({}),
            result: Ok(ToolOutput::with_attachments(
                "prefix image",
                vec![Content::Image {
                    media_type: "image/png".into(),
                    data: vec![4, 5, 6].into(),
                }],
            )),
        },
    });
    let suffix = Part::new(PartBody::Image {
        alt: None,
        media_type: "image/png".into(),
        data: vec![7, 8, 9].into(),
    });
    let target = submit(&mut c, root.id, "B");
    promote_input(&mut c, root.id, target.id, execution.id).unwrap();
    let receipt = Part::new(PartBody::Received {
        input_ids: vec![target.id],
    });
    confirm(
        &mut c,
        execution.id,
        vec![image.clone(), tool.clone(), receipt.clone(), suffix.clone()],
        Usage::default(),
        &[Consumption {
            input: target.id,
            part: receipt.id,
        }],
    )
    .unwrap();
    finish(
        &mut c,
        execution.id,
        MessageResult::Yielded,
        TIME.into(),
        Usage::default(),
    )
    .unwrap();
    // A TEXT value cannot be decoded as Vec<u8>; the suffix BLOB must not be read.
    c.execute_batch("DROP TRIGGER part_image_update").unwrap();
    c.execute(
        "UPDATE part_images SET data='not a blob' WHERE part_id=?1",
        [suffix.id.to_string()],
    )
    .unwrap();
    assert!(message(&c, execution.id).is_err());
    let rev = revision(&c, root.session_id);

    let (edited, _) = edit(&mut c, target.id, BranchId::new(), rev).unwrap();

    let prefix = history(&c, edited.id).unwrap().pop().unwrap();
    assert_eq!(
        prefix
            .parts
            .iter()
            .map(|part| &part.body)
            .collect::<Vec<_>>(),
        [&image.body, &tool.body]
    );
}

#[test]
fn editing_inside_one_receipt_retains_only_input_ids_before_the_target() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "A");
    let (trigger, execution) = claim(&mut c, root.id);
    let earlier = submit(&mut c, root.id, "C");
    let target = submit(&mut c, root.id, "B");
    let later = submit(&mut c, root.id, "D");
    for input in [&earlier, &target, &later] {
        promote_input(&mut c, root.id, input.id, execution.id).unwrap();
    }
    let receipt = Part::new(PartBody::Received {
        input_ids: vec![earlier.id, target.id, later.id],
    });
    let before = Part::text("before the batch");
    confirm(
        &mut c,
        execution.id,
        vec![
            before.clone(),
            receipt.clone(),
            Part::text("after the batch"),
        ],
        Usage::default(),
        &[
            Consumption {
                input: earlier.id,
                part: receipt.id,
            },
            Consumption {
                input: target.id,
                part: receipt.id,
            },
            Consumption {
                input: later.id,
                part: receipt.id,
            },
        ],
    )
    .unwrap();
    let original = finish(
        &mut c,
        execution.id,
        MessageResult::Yielded,
        TIME.into(),
        Usage::default(),
    )
    .unwrap();
    let rev = revision(&c, root.session_id);

    let (edited, draft) = edit(&mut c, target.id, BranchId::new(), rev).unwrap();

    assert_eq!(draft, target.input_content());
    let path = history(&c, edited.id).unwrap();
    assert_eq!(path.len(), 2);
    assert_eq!(path[0], trigger);
    let prefix = &path[1];
    assert_eq!(prefix.parts.len(), 2);
    assert_eq!(prefix.parts[0].body, before.body);
    assert_eq!(
        prefix.parts[1].body,
        PartBody::Received {
            input_ids: vec![earlier.id]
        }
    );
    assert_ne!(prefix.parts[1].id, receipt.id);
    let view = public_message(&c, root.session_id, prefix.id).unwrap();
    assert_eq!(
        view.overview.user_receipts,
        vec![crate::UserReceipt {
            part_id: prefix.parts[1].id,
            position: 1,
            input_ids: vec![earlier.id],
        }]
    );
    assert!(matches!(
        message(&c, earlier.id).unwrap().delivery(),
        Some(Delivery::Consumed { by })
            if by.message_id == execution.id && by.part_id == receipt.id
    ));
    assert!(pending(&c, edited.id).unwrap().is_empty());
    assert_eq!(message(&c, execution.id).unwrap(), original);
}

#[test]
fn editing_an_earlier_input_again_uses_the_selected_receipt_not_original_delivery() {
    let ReceiptFixture {
        mut c,
        root,
        trigger,
        execution,
        earlier,
        target,
        prefix,
        ..
    } = receipt_fixture();
    let rev = revision(&c, root.session_id);
    let (first, _) = edit(&mut c, target.id, BranchId::new(), rev).unwrap();
    let first_path = history(&c, first.id).unwrap();
    let first_prefix = first_path.last().unwrap();
    assert!(!first_path.iter().any(|message| message.id == execution.id));
    assert!(matches!(
        message(&c, earlier.id).unwrap().delivery(),
        Some(Delivery::Consumed { by }) if by.message_id == execution.id
    ));
    let rev = revision(&c, root.session_id);

    let (second, draft) = edit(&mut c, earlier.id, BranchId::new(), rev).unwrap();

    assert_eq!(draft, earlier.input_content());
    let second_path = history(&c, second.id).unwrap();
    assert_eq!(
        &second_path[..second_path.len() - 1],
        &first_path[..first_path.len() - 1]
    );
    let second_prefix = second_path.last().unwrap();
    assert_ne!(second_prefix.id, first_prefix.id);
    assert_eq!(second_prefix.parent_id, Some(trigger.id));
    assert_eq!(second_prefix.parts.len(), 1);
    assert_eq!(second_prefix.parts[0].body, prefix[0].body);
    assert_ne!(second_prefix.parts[0].id, first_prefix.parts[0].id);
    assert!(second_prefix.parts[0].provider.is_none());
    assert_eq!(second_prefix.usage(), Usage::default());
    assert!(public_message(&c, root.session_id, second_prefix.id)
        .unwrap()
        .overview
        .user_receipts
        .is_empty());
    assert!(pending(&c, second.id).unwrap().is_empty());
    assert_eq!(history(&c, first.id).unwrap(), first_path);
    assert_eq!(message(&c, execution.id).unwrap(), execution);
    assert_eq!(message(&c, earlier.id).unwrap(), earlier);
}

#[test]
fn editing_remaps_summary_coverage_and_clears_provider_data_without_recounting_usage() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "A");
    let (_, execution) = claim(&mut c, root.id);
    let mut covered = Part::text("covered prefix");
    covered.provider = Some(ProviderData {
        tools_hash: None,
        route: "route".into(),
        protocol: "anthropic".into(),
        model: "model".into(),
        data: json!({"signature": "old signature"}),
    });
    let usage = Usage {
        input_tokens: 31,
        output_tokens: 37,
        generation_ms: 41,
    };
    confirm(&mut c, execution.id, vec![covered.clone()], usage, &[]).unwrap();
    let summary = Part::new(PartBody::Summary {
        progress: ash_core::SummaryProgress::Finished {
            text: "summary of the covered prefix".into(),
            covered_through: execution.id,
            covered_part: Some(covered.id),
            elapsed_seconds: 1,
        },
    });
    confirm(&mut c, execution.id, vec![summary.clone()], usage, &[]).unwrap();
    let target = submit(&mut c, root.id, "B");
    promote_input(&mut c, root.id, target.id, execution.id).unwrap();
    let receipt = Part::new(PartBody::Received {
        input_ids: vec![target.id],
    });
    confirm(
        &mut c,
        execution.id,
        vec![receipt.clone(), Part::text("discarded suffix")],
        usage,
        &[Consumption {
            input: target.id,
            part: receipt.id,
        }],
    )
    .unwrap();
    let original = finish(
        &mut c,
        execution.id,
        MessageResult::Yielded,
        TIME.into(),
        usage,
    )
    .unwrap();
    let rev = revision(&c, root.session_id);

    let (edited, _) = edit(&mut c, target.id, BranchId::new(), rev).unwrap();

    let path = context(&c, edited.id).unwrap();
    let prefix = path.last().unwrap();
    assert_eq!(prefix.parts.len(), 2);
    assert_eq!(prefix.parts[0].body, covered.body);
    assert_ne!(prefix.id, execution.id);
    assert_ne!(prefix.parts[0].id, covered.id);
    assert_ne!(prefix.parts[1].id, summary.id);
    assert!(prefix.parts.iter().all(|part| part.provider.is_none()));
    assert_eq!(
        prefix.parts[1].body,
        PartBody::Summary {
            progress: ash_core::SummaryProgress::Finished {
                text: "summary of the covered prefix".into(),
                covered_through: prefix.id,
                covered_part: Some(prefix.parts[0].id),
                elapsed_seconds: 1,
            }
        }
    );
    assert_eq!(prefix.usage(), Usage::default());
    assert_eq!(message(&c, execution.id).unwrap(), original);
    let total_input: u64 = session_messages(&c, root.session_id)
        .iter()
        .map(|message| message.usage().input_tokens)
        .sum();
    assert_eq!(total_input, usage.input_tokens);
}

#[test]
fn edited_prefix_can_be_copied_and_extended_then_regenerated() {
    let ReceiptFixture {
        mut c,
        root,
        execution,
        earlier,
        target,
        ..
    } = receipt_fixture();
    let rev = revision(&c, root.session_id);
    let (edited, _) = edit(&mut c, target.id, BranchId::new(), rev).unwrap();
    let prefix = history(&c, edited.id).unwrap().pop().unwrap();
    let originals = session_messages(&c, root.session_id);
    let destination = SessionId::new();

    let copied = crate::copy::history(
        root.session_id,
        destination,
        branches(&c, root.session_id).unwrap(),
        originals.clone(),
    );

    let ids: HashMap<_, _> = originals
        .iter()
        .zip(&copied.messages)
        .map(|(original, copied)| (original.id, copied.id))
        .collect();
    let copied_prefix = copied
        .messages
        .iter()
        .find(|message| message.id == ids[&prefix.id])
        .unwrap();
    let copied_earlier = copied
        .messages
        .iter()
        .find(|message| message.id == ids[&earlier.id])
        .unwrap();
    let copied_execution = copied
        .messages
        .iter()
        .find(|message| message.id == ids[&execution.id])
        .unwrap();
    assert_eq!(
        copied_prefix.parts[1].body,
        PartBody::Received {
            input_ids: vec![copied_earlier.id]
        }
    );
    assert!(matches!(
        copied_earlier.delivery(),
        Some(Delivery::Consumed { by })
            if by.session_id == destination
                && by.message_id == copied_execution.id
                && by.part_id == copied_execution.parts[1].id
    ));
    assert_ne!(copied_execution.id, copied_prefix.id);
    let copied_branch = copied
        .branches
        .iter()
        .find(|branch| branch.id == copied.branch_ids[&edited.id])
        .unwrap();
    assert_eq!(copied_branch.head_message_id, Some(copied_prefix.id));
    assert!(copied_prefix
        .parts
        .iter()
        .all(|part| part.provider.is_none()));

    let trigger = message(&c, prefix.parent_id.unwrap()).unwrap();
    let rev = revision(&c, root.session_id);
    let (prefix_retry, submitted) = regenerate(
        &mut c,
        prefix.id,
        BranchId::new(),
        MessageId::new(),
        rev,
        TIME.into(),
    )
    .unwrap();
    assert_eq!(submitted.message.input_content(), trigger.input_content());
    let (retried_trigger, retried_execution) = claim(&mut c, prefix_retry.id);
    assert_eq!(retried_trigger.id, submitted.message.id);
    assert_eq!(retried_trigger.parent_id, trigger.parent_id);
    finish(
        &mut c,
        retried_execution.id,
        MessageResult::Yielded,
        TIME.into(),
        Usage::default(),
    )
    .unwrap();
    let rev = revision(&c, root.session_id);
    select(&mut c, root.session_id, edited.id, rev).unwrap();
    assert_eq!(history(&c, edited.id).unwrap().last().unwrap(), &prefix);

    let next = submit(&mut c, edited.id, "continue after edit");
    let (claimed, answer) = claim(&mut c, edited.id);
    assert_eq!(claimed.id, next.id);
    assert_eq!(claimed.parent_id, Some(prefix.id));
    confirm(
        &mut c,
        answer.id,
        vec![Part::text("new answer")],
        Usage::default(),
        &[],
    )
    .unwrap();
    finish(
        &mut c,
        answer.id,
        MessageResult::Yielded,
        TIME.into(),
        Usage::default(),
    )
    .unwrap();
    let rev = revision(&c, root.session_id);
    let (retry, submitted) = regenerate(
        &mut c,
        answer.id,
        BranchId::new(),
        MessageId::new(),
        rev,
        TIME.into(),
    )
    .unwrap();
    assert_eq!(submitted.message.input_content(), next.input_content());
    assert_eq!(history(&c, retry.id).unwrap().last().unwrap().id, prefix.id);
    let (retried, _) = claim(&mut c, retry.id);
    assert_eq!(retried.id, submitted.message.id);
    assert_eq!(retried.parent_id, Some(prefix.id));
    assert_eq!(message(&c, execution.id).unwrap(), execution);
    assert_eq!(message(&c, earlier.id).unwrap(), earlier);
}
