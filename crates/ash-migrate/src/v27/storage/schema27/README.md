# Offline schema 27

These SQL files freeze the direct schema27 layout for the migration preflight.
`official-chain-objects.json` contains the exact `sqlite_master` type and SQL
for the three objects whose text differs after the historical schema21→27
migration scripts. `official-chain16-objects.json` records two additional exact
variants produced by the schema16→27 script chain. Inspection accepts only the
direct or recorded exact text for each object and still requires the complete
object set, including triggers.
It does not normalize SQL literals or ignore unknown objects.

`crates/ash-app/tests/fixtures/schema27-official.py` generates an empty test
fixture by running the actual historical scripts. The CLI integration tests
exercise inspection, backup and apply from that fixture; they also reject a
missing trigger. The fixture generator is for temporary test directories only.
