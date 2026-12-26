use super::*;
use rusqlite::{params, OptionalExtension};

impl Database {
    pub fn upsert_secret_row(
        &self,
        name: &str,
        scope: &str,
        description: &str,
        nonce: &[u8],
        ciphertext: &[u8],
        masked_hint: &str,
    ) -> Result<EncryptedSecretRow> {
        let now = Utc::now().to_rfc3339();
        self.with_writer(|conn| {
            conn.execute(
                "INSERT INTO secrets (name, scope, description, nonce, ciphertext, masked_hint, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(name) DO UPDATE SET
                    scope = excluded.scope,
                    description = excluded.description,
                    nonce = excluded.nonce,
                    ciphertext = excluded.ciphertext,
                    masked_hint = excluded.masked_hint,
                    updated_at = excluded.updated_at",
                params![name, scope, description, nonce, ciphertext, masked_hint, now, now],
            )?;
            let row = conn.query_row(
                "SELECT name, scope, description, nonce, ciphertext, masked_hint, created_at, updated_at
                 FROM secrets WHERE name = ?1",
                params![name],
                |r| {
                    Ok(EncryptedSecretRow {
                        name: r.get(0)?,
                        scope: r.get(1)?,
                        description: r.get(2)?,
                        nonce: r.get(3)?,
                        ciphertext: r.get(4)?,
                        masked_hint: r.get(5)?,
                        created_at: r.get(6)?,
                        updated_at: r.get(7)?,
                    })
                },
            )?;
            Ok(row)
        })
    }

    pub fn get_secret_row(&self, name: &str) -> Result<Option<EncryptedSecretRow>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT name, scope, description, nonce, ciphertext, masked_hint, created_at, updated_at
                 FROM secrets WHERE name = ?1",
            )?;
            let row = stmt
                .query_row(params![name], |r| {
                    Ok(EncryptedSecretRow {
                        name: r.get(0)?,
                        scope: r.get(1)?,
                        description: r.get(2)?,
                        nonce: r.get(3)?,
                        ciphertext: r.get(4)?,
                        masked_hint: r.get(5)?,
                        created_at: r.get(6)?,
                        updated_at: r.get(7)?,
                    })
                })
                .optional()?;
            Ok(row)
        })
    }

    pub fn list_secret_rows(&self) -> Result<Vec<EncryptedSecretRow>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT name, scope, description, nonce, ciphertext, masked_hint, created_at, updated_at
                 FROM secrets ORDER BY name ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(EncryptedSecretRow {
                    name: r.get(0)?,
                    scope: r.get(1)?,
                    description: r.get(2)?,
                    nonce: r.get(3)?,
                    ciphertext: r.get(4)?,
                    masked_hint: r.get(5)?,
                    created_at: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn delete_secret_row(&self, name: &str) -> Result<bool> {
        self.with_writer(|conn| {
            let changed = conn.execute("DELETE FROM secrets WHERE name = ?1", params![name])?;
            Ok(changed > 0)
        })
    }
}