-- Text the user typed into a session's composer and has not sent, with the
-- cursor position in characters, so a restart or a crash keeps it. An empty
-- composer has no row. Rows disappear with their session.
CREATE TABLE session_composer_draft (
    session_id TEXT PRIMARY KEY NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    text TEXT NOT NULL CHECK (length(text) > 0),
    cursor INTEGER NOT NULL CHECK (cursor >= 0)
);

-- Chat prompts queued behind a session's running turn and not sent yet, in
-- submission order, each as its serialized prompt. A row leaves when its
-- prompt is sent, retracted, or cleared with the queue. Rows disappear with
-- their session.
CREATE TABLE session_queued_message (
    session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK (position >= 0),
    prompt TEXT NOT NULL,
    PRIMARY KEY (session_id, position)
);
