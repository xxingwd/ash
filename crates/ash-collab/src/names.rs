use crate::{state::Tree, store};
use ash_core::{SessionId, ToolError};
use fake::locales::{Data, EN};
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::BTreeSet;

/// Draw random dictionary names until one is unused, then take it.
///
/// The dictionary dwarfs any realistic tree, so `find` succeeds almost
/// immediately. If every draw collides, `names[0]` gets a numeric suffix.
pub(crate) fn next_agent_name(tree: &Tree) -> String {
    let names = EN::NAME_FIRST_NAME;
    let used = tree
        .nodes
        .values()
        .map(|node| node.name.as_str())
        .collect::<BTreeSet<_>>();
    (0..names.len())
        .map(|_| names[fake::rand::random_range(0..names.len())])
        .find(|name| !used.contains(name))
        .map_or_else(|| unique_name(names[0], &used), str::to_owned)
}

/// `name` itself when free, otherwise `name1`, `name2`, ... for the first free
/// suffix.
fn unique_name(name: &str, used: &BTreeSet<&str>) -> String {
    if !used.contains(name) {
        return name.to_owned();
    }
    let mut suffix = 1;
    loop {
        let candidate = format!("{name}{suffix}");
        if !used.contains(candidate.as_str()) {
            return candidate;
        }
        suffix += 1;
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MessageArgs {
    #[schemars(description = "Exact agent name returned by agent or list.")]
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
pub(crate) struct RemoveArgs {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_names_are_returned_as_is() {
        let used = ["Ann"].into_iter().collect();
        assert_eq!(unique_name("Ben", &used), "Ben");
    }

    #[test]
    fn taken_names_get_the_next_free_suffix() {
        let used = ["Ann", "Ann1"].into_iter().collect();
        assert_eq!(unique_name("Ann", &used), "Ann2");
    }

    #[test]
    fn new_trees_draw_names_from_the_dictionary() {
        let name = next_agent_name(&Tree::default());
        assert!(EN::NAME_FIRST_NAME.contains(&name.as_str()));
    }
}
