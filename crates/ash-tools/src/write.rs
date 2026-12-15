use std::{path::PathBuf, sync::Arc, time::Instant};

use ash_core::{define_tool_with_options, CancellationToken, Tool, ToolError, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::path::Workspace;

#[derive(Deserialize, JsonSchema)]
struct WriteArgs {
    /// File path, relative to the current directory or absolute
    path: String,
    /// Complete file content
    content: String,
}

pub fn tool(working_dir: Arc<Workspace>) -> Result<Arc<dyn Tool>, ToolError> {
    define_tool_with_options(
        "write",
        "Write complete content to a file. Creates missing parent directories and overwrites an existing file; use edit for local changes.",
        ash_core::ToolOptions { preview, ..Default::default() },
        move |ctx, args: WriteArgs| {
            let working_dir = Arc::clone(&working_dir);
            let deadline = ctx.require_deadline();
            let cancellation = ctx.cancellation;
            async move {
                let deadline = deadline?;
                let bytes = args.content.len();
                let result =
                    write_file(&working_dir, &args.path, args.content, cancellation, deadline)
                        .await?;
                let text = format!("Wrote {bytes} bytes to {}.", result.0.display());
                let receipt = result.1.and_then(|path| path.to_str().map(|path| ash_core::ToolResource::File {
                    path: path.into(), line: None, limit: None, read: false,
                })).map(Box::new);
                Ok(ToolOutput { receipt, ..ToolOutput::from(text) })
            }
        },
    )
}

async fn write_file(
    workspace: &Workspace,
    requested: &str,
    content: impl Into<String>,
    cancellation: CancellationToken,
    deadline: Instant,
) -> Result<(PathBuf, Option<PathBuf>), ToolError> {
    let requested = requested.to_string();
    let content = content.into();
    let path = workspace.path(&requested);
    crate::path::run_file_mutation(cancellation, deadline, move |cancellation, deadline| {
        let reported_path = path.full_path().to_path_buf();
        let path = path
            .write_target()
            .map_err(|error| ToolError::Execution(format!("cannot write file: {error}")))?;
        let destination = path.atomic_write(content.as_bytes(), None, &cancellation, deadline)?;
        Ok((reported_path, destination))
    })
    .await
}

fn preview(input: &serde_json::Value) -> ash_core::ToolPreview {
    let path = input["path"].as_str().unwrap_or_default();
    let mut preview = ash_core::ToolPreview::text(path);
    if !path.is_empty() {
        preview.resource = Some(ash_core::ToolResource::File {
            path: path.into(),
            line: input["offset"].as_u64(),
            limit: input["limit"].as_u64(),
            read: false,
        });
    }
    preview
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn creates_parent_directories_and_overwrites_files() {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(root.path()).unwrap();
        let added = write_file(
            &workspace,
            "src/new.rs",
            "first",
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap();
        let updated = write_file(
            &workspace,
            "src/new.rs",
            "second",
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap();

        assert_eq!(added.0, root.path().join("src/new.rs"));
        assert_eq!(updated.0, root.path().join("src/new.rs"));
        assert_eq!(
            tokio::fs::read_to_string(root.path().join("src/new.rs"))
                .await
                .unwrap(),
            "second"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn preserves_permissions_when_overwriting() {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(root.path()).unwrap();
        let path = root.path().join("existing.txt");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o640)
            .open(&path)
            .unwrap();

        write_file(
            &workspace,
            "existing.txt",
            "changed",
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap();

        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[tokio::test]
    async fn allows_writes_outside_the_workdir() {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(root.path()).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("outside.txt");

        let result = write_file(
            &workspace,
            target.to_str().unwrap(),
            "outside content",
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap();

        assert_eq!(result.0, target);
        assert_eq!(
            tokio::fs::read_to_string(&target).await.unwrap(),
            "outside content"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn writes_symlink_target_without_replacing_link() {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(root.path()).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("secret.txt");
        std::fs::write(&target, "secret").unwrap();
        std::os::unix::fs::symlink(&target, root.path().join("link.txt")).unwrap();

        let result = write_file(
            &workspace,
            "link.txt",
            "changed",
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap();

        assert_eq!(result.0, root.path().join("link.txt"));
        assert!(std::fs::symlink_metadata(root.path().join("link.txt"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "changed");
        assert_eq!(
            tokio::fs::read_to_string(root.path().join("link.txt"))
                .await
                .unwrap(),
            "changed"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn creates_file_after_resolving_symlink_parent_component() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(outside.path().join("nested")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("nested"), root.path().join("link"))
            .unwrap();

        write_file(
            &Workspace::new(root.path()).unwrap(),
            "link/../new.txt",
            "outside",
            CancellationToken::new(),
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(outside.path().join("new.txt")).unwrap(),
            "outside"
        );
        assert!(!root.path().join("new.txt").exists());
    }

    #[tokio::test]
    async fn cancelled_write_does_not_create_the_file() {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(root.path()).unwrap();
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        let error = write_file(
            &workspace,
            "new.txt",
            "content",
            cancellation,
            Instant::now() + Duration::from_mins(1),
        )
        .await
        .unwrap_err();

        assert!(matches!(error, ToolError::Cancelled));
        assert!(!root.path().join("new.txt").exists());
    }
}
