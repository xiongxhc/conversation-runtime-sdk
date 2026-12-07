-- Schema version 3: where each voice sample came from, a conversation or an audio file.
-- schema_migrations is rebuilt because its check enumerates the versions it accepts.

CREATE TABLE schema_migrations_next (
    version INTEGER PRIMARY KEY CHECK (version IN (1, 2, 3)),
    checksum TEXT NOT NULL CHECK (length(checksum) = 16)
) STRICT;
INSERT INTO schema_migrations_next (version, checksum) SELECT version, checksum FROM schema_migrations;
DROP TABLE schema_migrations;
ALTER TABLE schema_migrations_next RENAME TO schema_migrations;

ALTER TABLE voice_signatures ADD COLUMN source_kind TEXT NOT NULL DEFAULT 'conversation' CHECK (source_kind IN ('conversation', 'file'));
