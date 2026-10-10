#[derive(Debug, Clone)]
pub struct ModelOption {
    pub id: String,
    pub name: String,
    pub current: bool,
    pub recent: bool,
}

impl From<ash_app::ModelOption> for ModelOption {
    fn from(model: ash_app::ModelOption) -> Self {
        Self {
            id: model.id,
            name: model.name,
            current: model.current,
            recent: model.recent,
        }
    }
}
