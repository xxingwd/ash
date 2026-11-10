#!/usr/bin/env python3
"""Repair stale withdrawn followup promotions in an existing schema-19 database.

Preview: python3 scripts/repair-withdrawn-promotions.py --data-dir <directory>
Repair: stop Ash, then repeat with --apply. A private SQLite backup is made first.
Only steer_by on withdrawn followups is cleared; no schema or payload is changed.
Schema 18 databases should use migrate-schema19.py instead.
"""

from migration import backup_database, checked_transaction, open_database, run_cli
from withdrawn_promotions import apply, count


def repair(directory, write=False):
    with open_database(directory, write) as (database, connection):
        version = connection.execute('PRAGMA user_version').fetchone()[0]
        if version != 19:
            raise ValueError(f'requires schema 19; found {version}')
        repairs = count(connection)
        print(f'Found {repairs} withdrawn followup promotions.')
        if not write or not repairs:
            return None
        backup = backup_database(connection, database, 'withdrawn-promotions-repair')
        with checked_transaction(connection):
            apply(connection)
        print('Repaired successfully.')
        return backup


if __name__ == '__main__':
    run_cli(repair, __doc__)
