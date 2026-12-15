//! Read-only v47 preflight and export of an isolated Item candidate.
use crate::{database, flat_candidate_import, migration_files::OwnedTemp, InspectionError};
use rusqlite::{Connection, Transaction};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// New files outside the source directory. Neither file is installed as the live database.
pub struct CandidateOutput<'a> {
    pub candidate: &'a Path,
    pub backup: &'a Path,
}

/// Preflight or install the Item schema on a stopped v47 directory.
pub fn migrate_to_v48(
    directory: &Path,
    backup: Option<&Path>,
) -> Result<crate::Report, InspectionError> {
    let prepare = |source: &Transaction<'_>, target: &mut Connection| {
        let source_schema = database::version(source)?;
        let steps = match source_schema {
            crate::to_v47::TARGET_VERSION => {
                convert(source, target)?;
                database::validate_integrity(target)?;
                vec![crate::ITEM_SCHEMA_VERSION]
            }
            crate::ITEM_SCHEMA_VERSION => {
                crate::verify_item_schema(source)?;
                database::validate_integrity(source)?;
                vec![]
            }
            version => return Err(InspectionError::UnsupportedVersion(version)),
        };
        Ok(crate::Report {
            source_schema,
            target_schema: crate::ITEM_SCHEMA_VERSION,
            applied: backup.is_some() && !steps.is_empty(),
            steps,
            removed_acp_sessions: 0,
            disabled_sh_schedules: 0,
            conversion: None,
        })
    };
    match backup {
        Some(path) => database::apply(directory, path, |source, target| {
            let report = prepare(source, target)?;
            let applied = report.applied;
            Ok((report, applied))
        }),
        None => database::inspect(directory, |source| {
            let mut target =
                Connection::open_in_memory().map_err(|_| InspectionError::TargetStorage)?;
            prepare(source, &mut target)
        }),
    }
}

#[derive(Debug, serde::Serialize)]
pub struct CandidateReport {
    pub source_schema: i64,
    pub candidate_schema: i64,
    pub exported: bool,
    #[serde(flatten)]
    facts: flat_candidate_import::Report,
}

/// Inspect an Ash-locked v47 directory, optionally exporting the Item candidate and
/// an independent v47 backup from the same source snapshot. Never replace the source.
pub fn prepare_flat_candidate(
    directory: &Path,
    output: Option<CandidateOutput<'_>>,
) -> Result<CandidateReport, InspectionError> {
    // Only call this with the stopped source directory. The shared Ash lock
    // fences Ash processes; independent SQLite clients do not take this lock.
    let directory = directory
        .canonicalize()
        .map_err(|_| InspectionError::Directory)?;
    database::inspect(&directory, |source| {
        let source_schema = database::version(source)?;
        if source_schema != crate::to_v47::TARGET_VERSION {
            return Err(InspectionError::UnsupportedVersion(source_schema));
        }
        let (candidate_schema, facts) = match output {
            Some(ref output) => export(source, &directory, output)?,
            None => {
                let mut target =
                    Connection::open_in_memory().map_err(|_| InspectionError::TargetStorage)?;
                convert(source, &mut target)?
            }
        };
        Ok(CandidateReport {
            source_schema,
            candidate_schema,
            exported: output.is_some(),
            facts,
        })
    })
}

fn convert(
    source: &Transaction<'_>,
    target: &mut Connection,
) -> Result<(i64, flat_candidate_import::Report), InspectionError> {
    let facts =
        flat_candidate_import::build_snapshot(source, target).map_err(|err| err.inspection())?;
    crate::verify_item_schema(target)?;
    Ok((database::version(target)?, facts))
}

fn export(
    source: &Transaction<'_>,
    directory: &Path,
    output: &CandidateOutput<'_>,
) -> Result<(i64, flat_candidate_import::Report), InspectionError> {
    let (candidate_dir, candidate_path) = new_path(directory, output.candidate)?;
    let (backup_dir, backup_path) = new_path(directory, output.backup)?;
    if candidate_path == backup_path
        || sidecars(&candidate_path).any(|path| path == backup_path)
        || sidecars(&backup_path).any(|path| path == candidate_path)
    {
        return Err(InspectionError::CandidateOutput);
    }

    let candidate = OwnedTemp::new(&candidate_dir, ".ash-item-")
        .map_err(|_| InspectionError::CandidateOutput)?;
    let mut target = candidate
        .open(false)
        .map_err(|_| InspectionError::TargetStorage)?;
    let report = convert(source, &mut target)?;
    target.close().map_err(|_| InspectionError::TargetStorage)?;
    let reopened = candidate
        .open(true)
        .map_err(|_| InspectionError::TargetStorage)?;
    crate::verify_item_schema(&reopened)?;
    database::validate_integrity(&reopened)?;
    reopened
        .close()
        .map_err(|_| InspectionError::TargetStorage)?;
    candidate
        .sync()
        .map_err(|_| InspectionError::CandidateOutput)?;

    let backup = OwnedTemp::new(&backup_dir, ".ash-v47-").map_err(|_| InspectionError::Backup)?;
    let mut snapshot = backup.open(false).map_err(|_| InspectionError::Backup)?;
    database::copy(source, &mut snapshot).map_err(|_| InspectionError::Backup)?;
    snapshot
        .pragma_update(None, "journal_mode", "DELETE")
        .map_err(|_| InspectionError::Backup)?;
    snapshot.close().map_err(|_| InspectionError::Backup)?;
    let reopened = backup.open(true).map_err(|_| InspectionError::Backup)?;
    crate::to_v47::verify_layout(&reopened).map_err(|_| InspectionError::Backup)?;
    database::validate_integrity(&reopened).map_err(|_| InspectionError::Backup)?;
    reopened.close().map_err(|_| InspectionError::Backup)?;
    backup.sync().map_err(|_| InspectionError::Backup)?;

    publish(backup, &backup_path, &backup_dir).map_err(|_| InspectionError::Backup)?;
    publish(candidate, &candidate_path, &candidate_dir)
        .map_err(|_| InspectionError::CandidateOutput)?;
    Ok(report)
}

fn new_path(source_dir: &Path, path: &Path) -> Result<(PathBuf, PathBuf), InspectionError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(|_| InspectionError::CandidateOutput)?;
    let name = path.file_name().ok_or(InspectionError::CandidateOutput)?;
    let path = parent.join(name);
    if parent.starts_with(source_dir)
        || !unused(&path)
        || !sidecars(&path).all(|path| unused(&path))
    {
        return Err(InspectionError::CandidateOutput);
    }
    Ok((parent, path))
}

fn sidecars(path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    ["-wal", "-shm", "-journal"].into_iter().map(|suffix| {
        let mut name = path.as_os_str().to_os_string();
        name.push(suffix);
        PathBuf::from(name)
    })
}

fn unused(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

fn publish(file: OwnedTemp, path: &Path, parent: &Path) -> std::io::Result<()> {
    if !sidecars(path).all(|path| unused(&path)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "SQLite sidecar already exists",
        ));
    }
    file.publish(path, true)?;
    fs::File::open(parent)?.sync_all()
}
