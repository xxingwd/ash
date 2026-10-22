use std::path::{Path, PathBuf};

/// Ash data directory, i.e. `<user home>/.ash`.
///
/// The SQLite database, host lock and configuration files live below this
/// directory. Falls back to a relative `.ash` directory when the current
/// user's home directory cannot be determined.
#[must_use]
pub fn ash_data_dir() -> PathBuf {
    let base_dirs = directories::BaseDirs::new();
    ash_data_dir_from_home(base_dirs.as_ref().map(directories::BaseDirs::home_dir))
}

fn ash_data_dir_from_home(home_dir: Option<&Path>) -> PathBuf {
    home_dir.map_or_else(|| PathBuf::from(".ash"), |home| home.join(".ash"))
}

/// User-level agent directory, `<user home>/.agents`.
///
/// Global `AGENTS.md` and `skills/` live here. Returns `None` when the home
/// directory cannot be determined; callers skip that scope instead of reading
/// a relative fallback.
#[must_use]
pub fn user_agents_dir() -> Option<PathBuf> {
    user_agents_dir_from_home(
        directories::BaseDirs::new()
            .as_ref()
            .map(directories::BaseDirs::home_dir),
    )
}

fn user_agents_dir_from_home(home_dir: Option<&Path>) -> Option<PathBuf> {
    home_dir.map(|home| home.join(".agents"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ash_data_dir_is_under_the_user_home() {
        assert_eq!(
            ash_data_dir_from_home(Some(Path::new("user-home"))),
            PathBuf::from("user-home").join(".ash")
        );
    }

    #[test]
    fn ash_data_dir_falls_back_to_a_relative_dot_ash_dir() {
        assert_eq!(ash_data_dir_from_home(None), PathBuf::from(".ash"));
    }

    #[test]
    fn user_agents_dir_is_under_the_user_home() {
        assert_eq!(
            user_agents_dir_from_home(Some(Path::new("user-home"))),
            Some(PathBuf::from("user-home").join(".agents"))
        );
    }

    #[test]
    fn user_agents_dir_is_absent_without_a_home_directory() {
        assert_eq!(user_agents_dir_from_home(None), None);
    }
}
