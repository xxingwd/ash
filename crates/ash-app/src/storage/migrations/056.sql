-- Keep run history attached to the original schedule until both tables
-- have been copied. Dropping the parent first would cascade into the runs.
ALTER TABLE bot_schedules RENAME TO old_bot_schedules;
ALTER TABLE bot_schedule_runs RENAME TO old_bot_schedule_runs;
DROP INDEX bot_schedules_bot_id;
DROP INDEX bot_schedules_next_at;
DROP INDEX bot_schedule_runs_unfinished;

CREATE TABLE bot_schedules (
    id TEXT PRIMARY KEY NOT NULL,
    bot_id TEXT NOT NULL REFERENCES bots(session_id) ON DELETE CASCADE,
    config TEXT NOT NULL CHECK (json_valid(config)),
    code_state TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(code_state)),
    next_at INTEGER NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0)
) STRICT;

CREATE INDEX bot_schedules_bot_id ON bot_schedules(bot_id, id);

CREATE INDEX bot_schedules_next_at ON bot_schedules(next_at, id);

CREATE TABLE bot_schedule_runs (
    schedule_id TEXT NOT NULL REFERENCES bot_schedules(id) ON DELETE CASCADE,
    scheduled_at INTEGER NOT NULL,
    started_at INTEGER,
    finished_at INTEGER,
    result TEXT NOT NULL CHECK (json_valid(result)),
    stdout TEXT NOT NULL DEFAULT '',
    stderr TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (schedule_id, scheduled_at)
) STRICT;

CREATE UNIQUE INDEX bot_schedule_runs_unfinished ON bot_schedule_runs(schedule_id)
    WHERE finished_at IS NULL;

-- Bash notifications and unlimited timeouts have no exact Code Mode equivalent.
-- Keep the original options as comments and require review before activation.
WITH old AS (
    SELECT *, config->>'$.interval_seconds' AS seconds,
           config->>'$.action.kind' AS kind, config->>'$.action.script' AS script,
           coalesce(config->>'$.action.notify','none') AS notify,
           coalesce(config->>'$.action.timeout_seconds',30) AS timeout
    FROM old_bot_schedules
), converted AS (
    SELECT *, CASE
        WHEN kind='prompt' AND json_type(config,'$.action.prompt')='text'
            THEN json_object('kind','prompt','prompt',config->>'$.action.prompt')
        WHEN kind='script' AND json_type(config,'$.action.script')='text'
             AND notify IN ('none','inject','followup')
             AND typeof(timeout)='integer' AND timeout BETWEEN 1 AND 4294967295
            THEN json_object('kind','code','timeout_seconds',timeout,
                'code', '// Previous Bash settings enabled=' || (config->'$.enabled') ||
                        ', notify=' || notify ||
                        ', timeout=' || coalesce(config->'$.action.timeout_seconds','30') || char(10) ||
                        'const result = await tools.exec_command({cmd: ' || json_quote(script) || '});' || char(10) ||
                        'text(result);' || char(10) ||
                        'if (result.exit_code !== 0) throw new Error("Bash exit " + result.exit_code);')
        END AS action
    FROM old
)
-- An unrecognized configuration must violate NOT NULL and abort the upgrade.
INSERT INTO bot_schedules(id, bot_id, config, next_at, revision)
SELECT id, bot_id,
       CASE WHEN json_type(config,'$.interval_seconds')='integer' AND seconds BETWEEN 1 AND 4294967295
                 AND json_type(config,'$.name')='text' AND json_type(config,'$.enabled') IN ('true','false')
                 AND action IS NOT NULL
            THEN json_object(
                'name', config->>'$.name',
                'enabled', json(CASE WHEN kind='script' THEN 'false' ELSE config->'$.enabled' END),
                'trigger', json_object('kind','interval','seconds',seconds),
                'action', json(action)
            ) END,
       next_at, revision
FROM converted;

INSERT INTO bot_schedule_runs SELECT * FROM old_bot_schedule_runs;
DROP TABLE old_bot_schedule_runs;
DROP TABLE old_bot_schedules;
