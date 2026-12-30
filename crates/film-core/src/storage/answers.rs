//! Answers already given to a `POST`, replayed when the same `Idempotency-Key` comes back.

use crate::Core;
use crate::error::Result;

const KEPT_MS: i64 = 24 * 60 * 60 * 1000;

impl Core {
    pub async fn past_answer(&self, key: &str, route: &str) -> Result<Option<(u16, Vec<u8>)>> {
        let row: Option<(u16, Vec<u8>)> = sqlx::query_as(
            "SELECT status, body_sealed FROM idempotency WHERE key = ? AND route = ?",
        )
        .bind(key)
        .bind(route)
        .fetch_optional(self.db.reader())
        .await?;
        row.map(|(status, sealed)| Ok((status, self.vault.unseal(&context(key, route), &sealed)?)))
            .transpose()
    }

    pub async fn keep_answer(
        &self,
        key: &str,
        route: &str,
        status: u16,
        body: &[u8],
    ) -> Result<()> {
        sqlx::query(
            "INSERT OR REPLACE INTO idempotency (key, route, status, body_sealed, created_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(key)
        .bind(route)
        .bind(status)
        .bind(self.vault.seal(&context(key, route), body)?)
        .bind(crate::now_ms())
        .execute(self.db.writer())
        .await?;
        Ok(())
    }

    pub async fn forget_old_answers(&self, now_ms: i64) -> Result<()> {
        sqlx::query("DELETE FROM idempotency WHERE created_at < ?")
            .bind(now_ms - KEPT_MS)
            .execute(self.db.writer())
            .await?;
        Ok(())
    }
}

fn context(key: &str, route: &str) -> String {
    format!("idempotency:{route}:{key}")
}
