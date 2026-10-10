use std::path::PathBuf;

/// Entry points convert their arguments to these application values.
#[derive(Debug, Clone)]
pub struct AppConfig {
    pub data_dir: PathBuf,
    pub model: Option<String>,
    pub profile: String,
    pub skill: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            data_dir: ash_core::ash_data_dir(),
            model: None,
            profile: "default".into(),
            skill: None,
        }
    }
}
