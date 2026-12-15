//! Translate frozen v47 observations without opening the workspace or enabling extensions.
use ash_core::{ContextRecord, ContextUpdate, ItemBody, TurnId};
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::Path};

#[derive(Clone, Copy)]
pub(super) enum Edge {
    Initial(i64),
    Inbox(i64),
    Response(i64),
    Standalone(i64),
}

pub(super) struct Body {
    pub encoded: String,
    pub private: bool,
}

pub(super) fn project(execution: TurnId, edge: Edge, item: &ItemBody) -> Option<Body> {
    let (records, system) = match item {
        ItemBody::Context { update } => (std::slice::from_ref(update), None),
        ItemBody::ContextBaseline { values, system } if matches!(edge, Edge::Initial(_)) => {
            (values.as_slice(), Some(system))
        }
        _ => return None,
    };
    let private = system.is_some();
    let mut kinds = BTreeSet::new();
    if records.len() > 16
        || records
            .iter()
            .any(|record| !kinds.insert(record.kind()) || !valid_record(record, private))
    {
        return None;
    }
    let effect = if let Some(system) = system {
        if records.is_empty()
            || system != &ash_core::render_system(records)
            || serde_json::to_vec(&(records, system)).ok()?.len() > 512 * 1024
        {
            return None;
        }
        json!({"kind":"baseline","values":records,"system":system})
    } else {
        json!({"kind":"updates","updates":records,"reset_continuation":false})
    };
    let encoded = json!({"execution":execution,"at":anchor(edge),"effect":effect}).to_string();
    (encoded.len() <= 512 * 1024).then_some(Body { encoded, private })
}

fn anchor(edge: Edge) -> Value {
    let (kind, field, at) = match edge {
        Edge::Initial(at) => ("initial", "claimed_position", at),
        Edge::Inbox(at) => ("inbox", "received_mark_position", at),
        Edge::Response(at) => ("response", "response_end_position", at),
        Edge::Standalone(at) => ("standalone", "previous_position", at),
    };
    json!({"kind":kind, (field):at.to_string()})
}

fn valid_record(record: &ContextRecord, baseline: bool) -> bool {
    match &record.update {
        ContextUpdate::Instructions { files } => match files.as_slice() {
            [] => true,
            [file] => {
                let path = Path::new(&file.path);
                file.path.len() <= 4096
                    && file.body.len() <= 16 * 1024
                    && path.is_absolute()
                    && path.file_name().is_some_and(|name| name == "AGENTS.md")
            }
            _ => false,
        },
        ContextUpdate::Section { source, key, .. } => {
            key == "guidance"
                && (source == "skills"
                    || baseline && matches!(source.as_str(), "core" | "profile" | "collaboration"))
        }
        ContextUpdate::SkillCatalog { .. }
        | ContextUpdate::ActiveSkill { .. }
        | ContextUpdate::McpCatalog { .. }
        | ContextUpdate::Environment { .. } => true,
    }
}

use super::flat_session_plan::{Cut, Plan};
use ash_core::EffectiveContext;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct History<'a>(BTreeMap<i64, Vec<(i64, &'a ItemBody)>>);

impl<'a> History<'a> {
    pub fn push(&mut self, span: i64, at: i64, item: &'a ItemBody) {
        self.0.entry(span).or_default().push((at, item));
    }

    pub fn at(&self, plan: &Plan, mut head: Option<Cut>) -> Option<EffectiveContext> {
        let mut later = Vec::new();
        while let Some(Cut(span, at)) = head {
            for (_, body) in self
                .0
                .get(&span)
                .into_iter()
                .flatten()
                .rev()
                .filter(|(position, _)| *position <= at)
            {
                match body {
                    ItemBody::ContextBaseline { values, .. } => {
                        return Some(values.iter().chain(later.into_iter().rev()).collect());
                    }
                    ItemBody::Context { update } => later.push(update),
                    _ => unreachable!("only staged Context facts enter history"),
                }
            }
            head = plan.spans[(span - 1) as usize].parent;
        }
        None
    }
}
