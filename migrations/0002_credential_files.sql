-- The service account files, encrypted by the Worker (AES-256-GCM, key in the
-- secret CREDENTIALS_KEY). The native server keeps them in a directory instead.
CREATE TABLE IF NOT EXISTS credential_files (
    app TEXT PRIMARY KEY,
    sealed TEXT NOT NULL,
    updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
);
