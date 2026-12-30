//! Accounts on external services. Keys go in, and never come out.

use std::collections::HashMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use utoipa::ToSchema;

use crate::error::{Code, Error, Result};
use crate::events::Event;
use crate::services::debrid::{alldebrid, premiumize, realdebrid, torbox};
use crate::services::tmdb;
use crate::storage::memory::FOR_EVER;
use crate::storage::secret::Secret;
use crate::{Core, lock, now_ms};

/// An account that refused us is left alone this long, instead of being asked for each source.
const LEFT_ALONE: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Torbox,
    RealDebrid,
    Premiumize,
    AllDebrid,
    Tmdb,
}

impl Provider {
    pub const ALL: [Provider; 5] = [
        Provider::Torbox,
        Provider::RealDebrid,
        Provider::Premiumize,
        Provider::AllDebrid,
        Provider::Tmdb,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Torbox => "torbox",
            Self::RealDebrid => "real_debrid",
            Self::Premiumize => "premiumize",
            Self::AllDebrid => "all_debrid",
            Self::Tmdb => "tmdb",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    /// Turns torrents into videos that play at once.
    Debrid,
    /// Better descriptions, similar titles, suggestions.
    Metadata,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Account {
    pub provider: Provider,
    pub kind: AccountKind,
    pub connected: bool,
    /// Why its last request failed. Absent when it went well.
    pub problem: Option<Code>,
    /// End of the subscription, when the service tells.
    pub expires_at: Option<i64>,
    pub checked_at: Option<i64>,
}

/// What a service says about an account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscription {
    pub expires_at: Option<i64>,
}

impl Core {
    pub async fn accounts(&self) -> Result<Vec<Account>> {
        let mut accounts = Vec::new();
        for provider in Provider::ALL {
            accounts.push(self.account(provider).await?);
        }
        Ok(accounts)
    }

    async fn account(&self, provider: Provider) -> Result<Account> {
        let row: Option<(String, i64)> =
            sqlx::query_as("SELECT subscription, checked_at FROM accounts WHERE provider = ?")
                .bind(provider.name())
                .fetch_optional(self.db.reader())
                .await?;
        let subscription: Subscription = row
            .as_ref()
            .and_then(|(json, _)| serde_json::from_str(json).ok())
            .unwrap_or_default();
        Ok(Account {
            provider,
            kind: match provider {
                Provider::Tmdb => AccountKind::Metadata,
                _ => AccountKind::Debrid,
            },
            connected: row.is_some(),
            problem: lock(&self.account_problems)
                .get(&provider)
                .map(|(code, _)| *code),
            expires_at: subscription.expires_at,
            checked_at: row.map(|(_, checked_at)| checked_at),
        })
    }

    /// Saves a key once the service has accepted it.
    pub async fn connect(&self, provider: Provider, key: &Secret) -> Result<Account> {
        let key = Secret::new(key.expose().trim());
        if key.expose().is_empty() || key.expose().len() > 1000 {
            return Err(Error::invalid("the key is empty or too long"));
        }
        let subscription = match provider {
            Provider::Torbox => torbox::check(self, &key).await?,
            Provider::RealDebrid => realdebrid::check(self, &key).await?,
            Provider::Premiumize => premiumize::check(self, &key).await?,
            Provider::AllDebrid => alldebrid::check(self, &key).await?,
            Provider::Tmdb => tmdb::check(self, &key).await?,
        };
        sqlx::query(
            "INSERT OR REPLACE INTO accounts (provider, key_sealed, subscription, checked_at)
             VALUES (?, ?, ?, ?)",
        )
        .bind(provider.name())
        .bind(
            self.vault
                .seal(&context(provider), key.expose().as_bytes())?,
        )
        .bind(serde_json::to_string(&subscription)?)
        .bind(now_ms())
        .execute(self.db.writer())
        .await?;
        self.account_changed(provider).await;
        self.account(provider).await
    }

    pub async fn disconnect(&self, provider: Provider) -> Result<()> {
        sqlx::query("DELETE FROM accounts WHERE provider = ?")
            .bind(provider.name())
            .execute(self.db.writer())
            .await?;
        self.account_changed(provider).await;
        Ok(())
    }

    pub(crate) async fn account_key(&self, provider: Provider) -> Result<Option<Secret>> {
        let version = (self.changes.now(), 0);
        if let Some(keys) = self.memory.keys.get(version) {
            return Ok(keys.get(&provider).cloned());
        }
        let rows: Vec<(String, Vec<u8>)> =
            sqlx::query_as("SELECT provider, key_sealed FROM accounts")
                .fetch_all(self.db.reader())
                .await?;
        let mut keys = HashMap::new();
        for (name, sealed) in rows {
            if let Some(provider) = Provider::ALL.into_iter().find(|p| p.name() == name) {
                keys.insert(
                    provider,
                    self.vault.unseal_text(&context(provider), &sealed)?,
                );
            }
        }
        let keys = self.memory.keys.keep(version, FOR_EVER, keys);
        Ok(keys.get(&provider).cloned())
    }

    /// The refusal of a moment ago, when asking again would only give the same one.
    pub(crate) fn recent_refusal(&self, provider: Provider) -> Option<Error> {
        let problems = lock(&self.account_problems);
        let (code, since) = problems.get(&provider)?;
        (is_refusal(*code) && since.elapsed() < LEFT_ALONE)
            .then(|| Error::new(*code, "the account was refused a moment ago"))
    }

    pub(crate) fn note_account(&self, provider: Provider, error: Option<&Error>) {
        // What concerns one torrent says nothing about the account.
        let code = error.map(|e| e.code).filter(|c| {
            is_refusal(*c) || *c == Code::AccountLimitReached || error.is_some_and(|e| e.retryable)
        });
        let before = {
            let mut problems = lock(&self.account_problems);
            match code {
                Some(code) => problems.insert(provider, (code, Instant::now())),
                None if error.is_none() => problems.remove(&provider),
                None => return,
            }
        };
        if before.map(|(code, _)| code) != code {
            self.events.send(Event::AccountsChanged);
        }
    }

    async fn account_changed(&self, provider: Provider) {
        self.start_over();
        if provider == Provider::Tmdb {
            // Its cache keys are `...|tmdb|...`.
            self.forget_addon(provider.name()).await;
        }
        lock(&self.account_problems).remove(&provider);
        self.events.send(Event::AccountsChanged);
    }
}

pub(crate) fn is_refusal(code: Code) -> bool {
    matches!(
        code,
        Code::AccountKeyInvalid | Code::AccountPlanInsufficient
    )
}

fn context(provider: Provider) -> String {
    format!("accounts.key:{}", provider.name())
}
