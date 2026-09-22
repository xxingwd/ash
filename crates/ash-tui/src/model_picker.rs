use crate::picker::PickerState;

#[derive(Debug, Clone)]
pub struct ModelOption {
    pub id: String,
    pub name: String,
    pub current: bool,
    pub recent: bool,
}

#[derive(Debug)]
pub struct ModelPicker {
    all: Vec<ModelOption>,
    pub(crate) query: String,
    pub(crate) picker: PickerState<ModelOption>,
}

impl ModelPicker {
    pub(crate) fn new(items: Vec<ModelOption>) -> Self {
        Self {
            picker: PickerState::with_items(items.clone()),
            all: items,
            query: String::new(),
        }
    }

    pub(crate) fn filter(&mut self) {
        let query = self.query.to_lowercase();
        let items = self
            .all
            .iter()
            .filter(|item| {
                let text = format!("{} {}", item.name, item.id).to_lowercase();
                query.split_whitespace().all(|word| text.contains(word))
            })
            .cloned()
            .collect();
        self.picker.replace_items(items);
        self.picker.set_selected(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_names_and_providers_and_recovers_from_no_matches() {
        let mut picker = ModelPicker::new(vec![ModelOption {
            id: "gateway/coding".into(),
            name: "Coding Model".into(),
            current: true,
            recent: false,
        }]);
        picker.query = "GATE code".into();
        picker.filter();
        assert!(picker.picker.items().is_empty());
        picker.query = "GATE COD".into();
        picker.filter();
        assert_eq!(picker.picker.items().len(), 1);
    }
}
