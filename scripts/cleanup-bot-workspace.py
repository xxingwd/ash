#!/usr/bin/env python3
"""Explicit offline reclamation of one retired, empty Bot-owned workspace.

Stop Ash, preview with --project-id, then repeat with --apply. No files or parent
folders are removed, and no terminal is stopped. Nonempty or referenced workspaces
are retained. Legacy Bot/business directories without an ownership marker are never
adopted. A database backup cannot restore filesystem state; if metadata commit fails
after removing the empty directory, retry the same command to finish reclamation.
"""
import argparse
import contextlib
import os
import sqlite3
import subprocess
import uuid
from pathlib import Path

from migration import backup_database, checked_transaction, open_database


SUPPORTED_SCHEMAS = (25, 26, 27, 28, 35, 40, 41, 42, 43, 44, 45, 46, 47)


def ensure_no_terminals(directory, project_id):
    """Inspect only this App data directory's private tmux server, without killing it."""
    identity = uuid.uuid5(uuid.NAMESPACE_URL, str(directory))
    environment = os.environ.copy()
    for variable in ('TMUX', 'TMUX_TMPDIR'):
        environment.pop(variable, None)
    environment['LC_MESSAGES'] = 'C'
    try:
        result = subprocess.run(
            ['tmux', '-u', '-L', f'ash-{identity}', '-f', '/dev/null',
             'list-sessions', '-F', '#{session_name}'],
            env=environment, capture_output=True, text=True, timeout=5, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ValueError('cannot verify private tmux terminals; install/check tmux and retry') from error
    if result.returncode:
        error = result.stderr
        if error.startswith('no server running on ') or (
            error.startswith('error connecting to ') and '(No such file or directory)' in error
        ):
            return
        raise ValueError('cannot inspect private tmux server; no workspace was reclaimed')
    if any(name.startswith(f'{project_id}_') for name in result.stdout.splitlines()):
        raise ValueError('workspace still has live terminals; stop them explicitly before cleanup')


def candidate(connection, directory, project_id):
    row = connection.execute(
        'SELECT p.directory,w.project_id,w.bot_id FROM projects p '
        'LEFT JOIN bot_workspaces w ON w.project_id=p.id WHERE p.id=?', (project_id,),
    ).fetchone()
    if row is None:
        return None
    path, marker, owner = row
    if marker is None:
        raise ValueError('not a Bot-owned workspace; business and legacy directories are retained')
    if owner is not None:
        raise ValueError('workspace still belongs to a live Bot; delete the Bot first')
    referenced = connection.execute(
        'SELECT EXISTS(SELECT 1 FROM sessions WHERE project_id=?) '
        'OR EXISTS(SELECT 1 FROM session_workspaces WHERE project_id=?) '
        'OR EXISTS(SELECT 1 FROM bot_allowed_projects WHERE project_id=?)',
        (project_id, project_id, project_id),
    ).fetchone()[0]
    if referenced:
        raise ValueError('workspace is still referenced by Sessions, Copies, or project grants')
    expected = directory / 'bots' / project_id / 'workspace'
    if path != str(expected):
        raise ValueError('owned workspace path does not match data/bots/<ProjectId>/workspace')
    return expected


@contextlib.contextmanager
def empty_workspace(directory, project_id):
    """Keep ancestor FDs open; never follow a replaced bots/id/workspace symlink."""
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    with contextlib.ExitStack() as stack:
        parent = os.open(directory, flags)
        stack.callback(os.close, parent)
        stat = os.fstat(parent)
        identities = [(stat.st_dev, stat.st_ino)]
        try:
            for component in ('bots', project_id):
                parent = os.open(component, flags, dir_fd=parent)
                stack.callback(os.close, parent)
                stat = os.fstat(parent)
                identities.append((stat.st_dev, stat.st_ino))
            workspace = os.open('workspace', flags, dir_fd=parent)
            stack.callback(os.close, workspace)
            stat = os.fstat(workspace)
            identities.append((stat.st_dev, stat.st_ino))
        except FileNotFoundError:
            # Handles a prior successful rmdir followed by a failed DB commit.
            yield None, tuple(identities)
            return
        except OSError as error:
            raise ValueError('refusing a symlink or non-directory workspace path') from error
        with os.scandir(workspace) as entries:
            if next(entries, None) is not None:
                raise ValueError('workspace is not empty; retain or move its files explicitly before cleanup')
        yield parent, tuple(identities)


def cleanup(directory, project_id, write=False):
    """Reclaim one unreferenced empty workspace; preview and completed retry return False."""
    if str(uuid.UUID(project_id)) != project_id:
        raise ValueError('project-id must be a canonical UUID')
    with open_database(directory, write) as (database, connection):
        version = connection.execute('PRAGMA user_version').fetchone()[0]
        if version not in SUPPORTED_SCHEMAS:
            supported = ', '.join(map(str, SUPPORTED_SCHEMAS))
            raise ValueError(f'requires schema {supported}; found {version}')
        path = candidate(connection, database.parent, project_id)
        if path is None:
            print(f'Project {project_id} does not exist; nothing to reclaim.')
            return False
        ensure_no_terminals(database.parent, project_id)
        with empty_workspace(database.parent, project_id) as (_, identity):
            print(f'Retired empty workspace: {path}')
            if not write:
                print('Preview only: no files, directories, or metadata changed. Stop Ash before --apply.')
                return False
            backup_database(connection, database, 'bot-workspace-cleanup')
            # ash.lock excludes normal App admission, and BEGIN IMMEDIATE excludes
            # concurrent SQL writers. Recheck references under that write boundary.
            with checked_transaction(connection):
                if candidate(connection, database.parent, project_id) != path:
                    raise ValueError('workspace identity changed; preview again')
                with empty_workspace(database.parent, project_id) as (parent, current_identity):
                    if current_identity != identity:
                        raise ValueError('workspace directory identity changed; preview again')
                    if parent is not None:
                        try:
                            os.rmdir('workspace', dir_fd=parent)
                        except FileNotFoundError:
                            pass
                        os.fsync(parent)
                connection.execute('DELETE FROM bot_workspaces WHERE project_id=?', (project_id,))
                connection.execute('DELETE FROM projects WHERE id=?', (project_id,))
        print('Reclaimed workspace metadata and empty directory; parent folders and all files retained.')
        return True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--data-dir', type=Path, default=Path.home() / '.ash')
    parser.add_argument('--project-id', required=True)
    parser.add_argument('--apply', action='store_true')
    args = parser.parse_args()
    try:
        cleanup(args.data_dir, args.project_id, args.apply)
    except (ValueError, OSError, sqlite3.Error) as error:
        parser.exit(1, f'{error}\n')


if __name__ == '__main__':
    main()
