#!/usr/bin/env python3
"""Offline schema 24 → 25: generic Bot configuration and explicit workspace grants.

Preview first with Ash stopped. Existing directories, workspace bindings, messages,
channel routes and model overrides are not moved or rewritten. Existing Bots gain
local tools under the new generic assistant policy: --apply additionally requires
--accept-bot-policy-change when Bots exist. Custom or legacy non-strict Profiles
that cannot be represented by the new configuration are rejected, not discarded.
No project files are created or deleted and no execution is authorized.
"""
import argparse
import contextlib
import copy
import json
import re
import sqlite3
from pathlib import Path

from migration import encode, migrate as migrate_database, open_database

ROOT = Path(__file__).resolve().parent.parent
SOURCE_SCHEMA24 = (ROOT / 'scripts/fixtures/bots-source-schema24.sql').read_text()
PROFILES = json.loads((ROOT / 'scripts/fixtures/bot-profiles-schema25.json').read_text())
BOT_WORKSPACES_SCHEMA25 = '''CREATE TABLE bot_workspaces(
    project_id TEXT PRIMARY KEY REFERENCES projects(id),
    bot_id TEXT UNIQUE REFERENCES bots(session_id) ON DELETE SET NULL
);'''
BOT_ALLOWED_PROJECTS_SCHEMA25 = '''CREATE TABLE bot_allowed_projects(
    bot_id TEXT NOT NULL REFERENCES bots(session_id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES projects(id),
    PRIMARY KEY(bot_id,project_id)
);'''


def normalized_sql(sql):
    return re.sub(r'\s+|"', '', sql).casefold()


def validate_schema24(c):
    for name in ['bot_workspaces', 'bot_allowed_projects']:
        if c.execute('SELECT 1 FROM sqlite_master WHERE name=?', (name,)).fetchone():
            raise ValueError(f'requires schema 24: {name} already exists')
    with contextlib.closing(sqlite3.connect(':memory:')) as expected:
        expected.executescript(SOURCE_SCHEMA24)
        for table in ['projects', 'sessions', 'bots', 'session_workspaces', 'channels', 'agent_creations', 'host_operations']:
            for pragma in ['table_info', 'foreign_key_list', 'index_list']:
                if c.execute(f'PRAGMA {pragma}({table})').fetchall() != expected.execute(f'PRAGMA {pragma}({table})').fetchall():
                    raise ValueError(f'requires schema 24: unexpected {table} shape')
            actual = c.execute("SELECT sql FROM sqlite_master WHERE type='table' AND name=?", (table,)).fetchone()
            frozen = expected.execute("SELECT sql FROM sqlite_master WHERE type='table' AND name=?", (table,)).fetchone()
            if actual is None or normalized_sql(actual[0]) != normalized_sql(frozen[0]):
                raise ValueError(f'requires schema 24: unexpected {table} constraints')
            if c.execute("SELECT 1 FROM sqlite_master WHERE type='trigger' AND tbl_name=?", (table,)).fetchone():
                raise ValueError(f'requires schema 24: unexpected {table} trigger')


def convert_profile(profile, bot):
    if not isinstance(profile, dict):
        raise ValueError(f'Bot {bot}: missing explicit Profile; export and resolve configuration before migration')
    fixed = {key: value for key, value in profile.items() if key not in {'skills', 'mcp_servers'}}
    old = {key: value for key, value in PROFILES['legacy'].items() if key not in {'skills', 'mcp_servers'}}
    if fixed != old:
        raise ValueError(f'Bot {bot}: custom or non-strict Profile cannot be converted without dropping constraints')
    result = copy.deepcopy(PROFILES['generic'])
    for field in ['skills', 'mcp_servers']:
        names = profile.get(field)
        if names is not None and (not isinstance(names, list) or any(not isinstance(name, str) or not name.strip() for name in names) or len(names) != len(set(names))):
            raise ValueError(f'Bot {bot}: invalid {field} selection')
        result[field] = names
    return result


def conversion_plans(c):
    plans = []
    for bot, raw, name, enabled, override, creation in c.execute(
        'SELECT b.session_id,s.config,s.name,b.enabled,b.model_override,b.creation_spec '
        'FROM bots b JOIN sessions s ON s.id=b.session_id ORDER BY b.session_id'
    ):
        config = json.loads(raw)
        if set(config) - {'model', 'profile', 'system_prompt'}:
            raise ValueError(f'Bot {bot}: unrecognized fixed configuration fields')
        if config.get('system_prompt') not in (None, PROFILES['base_system_prompt']):
            raise ValueError(f'Bot {bot}: fixed custom system_prompt cannot be converted without dropping constraints')
        profile = convert_profile(config.get('profile'), bot)
        config['profile'] = profile
        original = json.loads(creation)
        if set(original) != {'id', 'project_id', 'config'} or original['id'] != bot:
            raise ValueError(f'Bot {bot}: unrecognized creation identity')
        initial = original['config']
        if set(initial) != {'name', 'profile', 'model', 'enabled'}:
            raise ValueError(f'Bot {bot}: unrecognized creation configuration')
        initial_profile = convert_profile(initial['profile'], bot)
        original = {'id': bot, 'config': {
            'name': initial['name'], 'model': initial['model'],
            'skills': initial_profile['skills'], 'mcp_servers': initial_profile['mcp_servers'],
            'allowed_projects': [], 'enabled': initial['enabled'],
        }}
        # The current enabled/model_override columns remain authoritative. The
        # original creation values remain original, not today's edited settings.
        plans.append((bot, encode(config), encode(original)))
    return plans


def apply(c, accept_bot_policy_change=False):
    validate_schema24(c)
    plans = conversion_plans(c)
    if plans and not accept_bot_policy_change:
        raise ValueError('existing Bots require --accept-bot-policy-change; preview and review the local-tool capability increase')
    c.execute(BOT_WORKSPACES_SCHEMA25)
    c.execute(BOT_ALLOWED_PROJECTS_SCHEMA25)
    for bot, config, creation in plans:
        c.execute('UPDATE sessions SET config=? WHERE id=?', (config, bot))
        c.execute('UPDATE bots SET creation_spec=? WHERE session_id=?', (creation, bot))
    # No ownership markers or extra grants are inferred for old Bots. Their
    # existing workspace is always available without adopting user directories.


def migrate(directory, write=False, *, accept_bot_policy_change=False):
    with open_database(directory, False) as (_, c):
        if c.execute('PRAGMA user_version').fetchone()[0] == 24:
            validate_schema24(c)
            plans = conversion_plans(c)
            print(f'{len(plans)} existing Bots: preserve directories/model overrides; no extra workspace grants.')
            if plans:
                print('Policy change: generic local tools replace the coordinator-only Profile. Review --accept-bot-policy-change.')
            if write and plans and not accept_bot_policy_change:
                raise ValueError('existing Bots require --accept-bot-policy-change; no backup or writes were performed')
    return migrate_database(directory, write, source_version=24, target_version=25,
                            apply_migration=lambda c: apply(c, accept_bot_policy_change))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--data-dir', type=Path, default=Path.home() / '.ash')
    parser.add_argument('--apply', action='store_true')
    parser.add_argument('--accept-bot-policy-change', action='store_true')
    args = parser.parse_args()
    try:
        migrate(args.data_dir, args.apply, accept_bot_policy_change=args.accept_bot_policy_change)
    except (ValueError, sqlite3.Error) as error:
        parser.exit(1, f'{error}\n')
