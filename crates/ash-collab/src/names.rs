use crate::{state::Tree, store};
use ash_core::{SessionId, ToolError};
use fake::locales::{Data, EN};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;

pub(crate) fn agent_name<'a>(index: usize, used: impl Iterator<Item = &'a str>) -> String {
    let names = EN::NAME_FIRST_NAME;
    available_name(names[index % names.len()], index / names.len(), used)
}

pub(crate) fn next_agent_name(tree: &Tree) -> String {
    let index = tree.nodes.len();
    agent_name(index, tree.nodes.values().map(|node| node.name.as_str()))
}

fn numbered(name: &str, repetition: usize) -> String {
    if repetition == 0 {
        name.into()
    } else {
        format!("{name}-{}", repetition + 1)
    }
}

fn available_name<'a>(
    name: &str,
    mut repetition: usize,
    used: impl Iterator<Item = &'a str>,
) -> String {
    let used = used.collect::<BTreeSet<_>>();
    let mut candidate = numbered(name, repetition);
    while used.contains(candidate.as_str()) {
        repetition += 1;
        candidate = numbered(name, repetition);
    }
    candidate
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MessageArgs {
    #[schemars(
        description = "Exact agent name returned by agent, list, or collaboration_context."
    )]
    pub agent: String,
    pub message: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReceiveArgs {
    pub agent: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListArgs {
    pub agent: Option<String>,
}

impl Tree {
    pub(crate) fn agent_id(&self, name: &str) -> Result<SessionId, ToolError> {
        self.nodes
            .values()
            .find(|node| node.name == name)
            .map(|node| node.identity.id())
            .ok_or_else(|| {
                store::error(format!(
                    "unknown agent: {name}; use list to inspect available agents"
                ))
            })
    }

    pub(crate) fn agent_name(&self, id: SessionId) -> &str {
        self.nodes
            .get(&id)
            .map_or("root", |node| node.name.as_str())
    }

    pub(crate) fn named(&self, mut record: Value) -> Result<Value, ToolError> {
        let Value::Object(fields) = &mut record else {
            return Ok(record);
        };
        if fields.contains_key("agent_id") {
            fields.remove("name");
        }
        for (internal, external) in [
            ("agent_id", "agent"),
            ("parent_id", "parent"),
            ("sender_id", "sender"),
            ("receiver_id", "receiver"),
            ("owner_id", "owner"),
        ] {
            if let Some(value) = fields.remove(internal) {
                let value = if value.is_null() {
                    value
                } else {
                    let id = serde_json::from_value(value).map_err(store::error)?;
                    Value::from(self.agent_name(id))
                };
                fields.insert(external.into(), value);
            }
        }
        for key in ["result", "pending", "agents", "children"] {
            let Some(value) = fields.get_mut(key) else {
                continue;
            };
            match value {
                Value::Array(records) => {
                    for record in records {
                        *record = if record.is_string() {
                            let id =
                                serde_json::from_value(record.clone()).map_err(store::error)?;
                            Value::from(self.agent_name(id))
                        } else {
                            self.named(record.take())?
                        };
                    }
                }
                Value::Object(_) => *value = self.named(value.take())?,
                _ => {}
            }
        }
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indices_cover_the_dictionary_then_add_suffixes() {
        let count = EN::NAME_FIRST_NAME.len();
        let names = (0..count * 2)
            .map(|index| agent_name(index, std::iter::empty()))
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(names.len(), count * 2);
        assert_eq!(agent_name(0, std::iter::empty()), "Aaliyah");
        assert_eq!(agent_name(1, std::iter::empty()), "Aaron");
        assert_eq!(agent_name(count, std::iter::empty()), "Aaliyah-2");
        assert_eq!(agent_name(count * 2, std::iter::empty()), "Aaliyah-3");
    }

    #[test]
    fn suffixes_skip_names_already_in_use() {
        assert_eq!(
            available_name("Aaron", 0, ["Aaron", "Aaron-2"].into_iter()),
            "Aaron-3"
        );
        assert_eq!(
            available_name("Aaliyah", 1, ["Aaliyah", "Aaliyah-2"].into_iter()),
            "Aaliyah-3"
        );
    }
}
