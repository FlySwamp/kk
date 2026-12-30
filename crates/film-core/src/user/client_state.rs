//! A free place where each interface keeps what it wants to find again, such as its theme.

use serde_json::Value;

use crate::error::{Code, Error, Result};
use crate::{Core, now_ms};

const MAX_VALUE_BYTES: usize = 64 * 1024;
const MAX_NAME_LEN: usize = 100;
const MAX_KEYS: i64 = 1000;

impl Core {
    pub async fn client_state(&self, client: &str, key: &str) -> Result<Value> {
        let value: Option<String> = sqlx::query_scalar(
            "SELECT value FROM client_state WHERE profile_id = 1 AND client = ? AND key = ?",
        )
        .bind(client)
        .bind(key)
        .fetch_optional(self.db.reader())
        .await?;
        let value = value.ok_or_else(|| Error::not_found("this key"))?;
        Ok(serde_json::from_str(&value)?)
    }

    pub async fn set_client_state(&self, client: &str, key: &str, value: &Value) -> Result<()> {
        for name in [client, key] {
            if name.is_empty() || name.len() > MAX_NAME_LEN {
                return Err(Error::invalid(format!(
                    "client and key must have 1 to {MAX_NAME_LEN} characters"
                )));
            }
        }
        let value = value.to_string();
        if value.len() > MAX_VALUE_BYTES {
            return Err(Error::new(
                Code::TooLarge,
                format!("a value has {MAX_VALUE_BYTES} bytes at most"),
            ));
        }
        let done = sqlx::query(
            "INSERT INTO client_state (client, key, value, updated_at)
             SELECT ?1, ?2, ?3, ?4 WHERE
                (SELECT count(*) FROM client_state WHERE client = ?1 AND key <> ?2) < ?5
             ON CONFLICT DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        )
        .bind(client)
        .bind(key)
        .bind(value)
        .bind(now_ms())
        .bind(MAX_KEYS)
        .execute(self.db.writer())
        .await?;
        if done.rows_affected() == 0 {
            return Err(Error::invalid(format!(
                "a client has {MAX_KEYS} keys at most"
            )));
        }
        Ok(())
    }

    pub async fn remove_client_state(&self, client: &str, key: &str) -> Result<()> {
        sqlx::query("DELETE FROM client_state WHERE profile_id = 1 AND client = ? AND key = ?")
            .bind(client)
            .bind(key)
            .execute(self.db.writer())
            .await?;
        Ok(())
    }
}
