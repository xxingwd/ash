#!/usr/bin/env python3
"""Offline schema 18 → 19: persist project order.

Initialize positions by the old project rowid (an approximation of registration
order, not a recoverable historical user order). Clear stale promotions on withdrawn
followups, including copied histories. Preserve archived positions and all other
data. Stop Ash before --apply.
"""

from migration import migrate as migrate_database, run_cli
from withdrawn_promotions import apply as repair_withdrawn_promotions


def apply(connection):
    projects = connection.execute('SELECT id FROM projects ORDER BY rowid').fetchall()
    connection.execute('ALTER TABLE projects ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0')
    connection.executemany('UPDATE projects SET sort_order=? WHERE id=?',
                           ((position, project) for position, (project,) in enumerate(projects)))
    repair_withdrawn_promotions(connection)


def migrate(directory, write=False):
    return migrate_database(directory, write, source_version=18, target_version=19,
                            apply_migration=apply)


if __name__ == '__main__':
    run_cli(migrate, __doc__)
