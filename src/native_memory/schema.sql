CREATE TABLE projects (
    id INTEGER PRIMARY KEY,
    workspace TEXT NOT NULL UNIQUE,
    alias TEXT NOT NULL
);
CREATE TABLE sessions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project INTEGER NOT NULL REFERENCES projects(id),
    alias TEXT NOT NULL,
    audience TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0,
    updated INTEGER NOT NULL,
    metadata TEXT NOT NULL,
    turn INTEGER NOT NULL DEFAULT 0,
    UNIQUE(project, alias)
);
CREATE INDEX session_listing ON sessions(project, audience, updated DESC);
CREATE TABLE payloads (
    id INTEGER PRIMARY KEY,
    session INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    digest BLOB NOT NULL,
    body TEXT NOT NULL,
    UNIQUE(session, digest)
);
CREATE TABLE projection (
    session INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    payload INTEGER NOT NULL REFERENCES payloads(id) ON DELETE CASCADE,
    PRIMARY KEY(session, position)
) WITHOUT ROWID;
CREATE TABLE events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    turn INTEGER NOT NULL,
    project INTEGER REFERENCES projects(id),
    recorded INTEGER NOT NULL,
    kind TEXT NOT NULL,
    actor TEXT,
    external_id TEXT,
    payload INTEGER NOT NULL REFERENCES payloads(id) ON DELETE CASCADE,
    searchable TEXT NOT NULL,
    UNIQUE(session, seq)
);
CREATE INDEX events_by_turn ON events(session, turn, seq);
CREATE VIRTUAL TABLE event_fts USING fts5(searchable, content='events', content_rowid='id', tokenize='porter unicode61');
INSERT INTO event_fts(event_fts, rank) VALUES('secure-delete', 1);
CREATE TRIGGER event_insert AFTER INSERT ON events BEGIN
    INSERT INTO event_fts(rowid, searchable) VALUES (new.id, new.searchable);
END;
CREATE TRIGGER event_delete AFTER DELETE ON events BEGIN
    INSERT INTO event_fts(event_fts,rowid,searchable) VALUES ('delete',old.id,old.searchable);
END;
CREATE TABLE imports (
    workspace TEXT NOT NULL,
    alias TEXT NOT NULL,
    digest BLOB NOT NULL,
    PRIMARY KEY(workspace, alias)
);
CREATE TABLE jobs (
    session INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    turn INTEGER NOT NULL,
    attempt INTEGER NOT NULL DEFAULT 0,
    available INTEGER NOT NULL DEFAULT 0,
    lease TEXT,
    lease_until INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    PRIMARY KEY(session, turn)
);
CREATE TABLE dm_projects (
    audience TEXT PRIMARY KEY,
    project INTEGER NOT NULL REFERENCES projects(id)
);
CREATE TABLE claims (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    turn INTEGER NOT NULL,
    project INTEGER REFERENCES projects(id),
    kind TEXT NOT NULL,
    subject TEXT NOT NULL,
    assertion TEXT NOT NULL,
    status TEXT NOT NULL,
    recorded INTEGER NOT NULL,
    effective INTEGER,
    source INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    excerpt TEXT NOT NULL,
    version TEXT NOT NULL,
    UNIQUE(session, turn, kind, subject, assertion, source)
);
CREATE INDEX claims_by_subject ON claims(project, subject, recorded);
CREATE VIRTUAL TABLE claim_fts USING fts5(subject, assertion, content='claims', content_rowid='id', tokenize='porter unicode61');
INSERT INTO claim_fts(claim_fts, rank) VALUES('secure-delete', 1);
CREATE TRIGGER claim_insert AFTER INSERT ON claims BEGIN
    INSERT INTO claim_fts(rowid,subject,assertion) VALUES (new.id,new.subject,new.assertion);
END;
CREATE TRIGGER claim_delete AFTER DELETE ON claims BEGIN
    INSERT INTO claim_fts(claim_fts,rowid,subject,assertion) VALUES ('delete',old.id,old.subject,old.assertion);
END;
CREATE TABLE relations (
    newer INTEGER NOT NULL REFERENCES claims(id) ON DELETE CASCADE,
    older INTEGER NOT NULL REFERENCES claims(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    PRIMARY KEY(newer, older, kind)
);
CREATE TABLE embeddings (
    event INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    model TEXT NOT NULL,
    -- Little-endian f32: the whole message, then for a user's message each sentence.
    vector BLOB NOT NULL,
    PRIMARY KEY(event, model)
);
CREATE TABLE suppression (
    source INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    subject TEXT NOT NULL,
    PRIMARY KEY(source, subject)
);
CREATE TABLE deleted_sessions (
    workspace TEXT NOT NULL,
    alias TEXT NOT NULL,
    PRIMARY KEY(workspace, alias)
);
