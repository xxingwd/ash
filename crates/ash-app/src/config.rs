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

#[cfg(unix)]
pub(crate) fn terminal_shell(variable: &str) -> std::io::Result<PathBuf> {
    let shell =
        std::env::var_os(variable).map_or_else(|| PathBuf::from("/bin/bash"), PathBuf::from);
    if !shell.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{variable} must be an absolute executable path"),
        ));
    }
    Ok(shell)
}
