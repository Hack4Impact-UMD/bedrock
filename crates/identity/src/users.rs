use anyhow::Result;
use chrono::{DateTime, Utc};
use db::PgPool;
use sqlx::prelude::FromRow;
use uuid::Uuid;

use crate::identity::UserId;

#[derive(FromRow, Clone, Debug)]
pub struct User {
    pub id: Uuid,
    pub github_id: i64,
    pub login: String,
    pub display_name: Option<String>,
    pub is_org_admin: bool,
    pub membership_verified_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

pub trait UserRepo {
    fn upsert_verified(
        &self,
        github_id: i64,
        login: &str,
        display_name: Option<&str>,
        is_org_admin: bool,
    ) -> impl Future<Output = Result<User>> + Send;
    fn get(&self, id: UserId) -> impl Future<Output = Result<Option<User>>> + Send;
}

#[derive(Clone)]
pub struct PostgresUserRepo {
    db: PgPool,
}

impl PostgresUserRepo {
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

impl UserRepo for PostgresUserRepo {
    async fn upsert_verified(
        &self,
        github_id: i64,
        login: &str,
        display_name: Option<&str>,
        is_org_admin: bool,
    ) -> Result<User> {
        let user: User = sqlx::query_as(
            r"
        insert into identity.users (github_id, login, display_name, is_org_admin)
        values ($1, $2, $3, $4)
        on conflict (github_id) do update
        set login = excluded.login,
            display_name = excluded.display_name,
            is_org_admin = excluded.is_org_admin,
            membership_verified_at = now()
        returning *
        ",
        )
        .bind(github_id)
        .bind(login)
        .bind(display_name)
        .bind(is_org_admin)
        .fetch_one(&self.db)
        .await?;

        Ok(user)
    }

    async fn get(&self, id: UserId) -> Result<Option<User>> {
        let user: Option<User> = sqlx::query_as(
            r"
        select * from identity.users
        where id = $1
        ",
        )
        .bind(id.0)
        .fetch_optional(&self.db)
        .await?;

        Ok(user)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test(migrations = "../db/migrations")]
    async fn upsert_refreshes_the_same_user(pool: PgPool) {
        let repo = PostgresUserRepo::new(pool);
        let first = repo
            .upsert_verified(1, "old", Some("Old Name"), true)
            .await
            .unwrap();
        let second = repo.upsert_verified(1, "new", None, false).await.unwrap();

        assert_eq!(second.id, first.id);
        assert_eq!(first.display_name.as_deref(), Some("Old Name"));
        assert_eq!(second.login, "new");
        assert_eq!(second.display_name, None);
        assert!(!second.is_org_admin);
        assert!(second.membership_verified_at > first.membership_verified_at);

        let stored = repo.get(UserId(first.id)).await.unwrap().unwrap();
        assert_eq!(stored.login, "new");
        assert!(repo.get(UserId(Uuid::new_v4())).await.unwrap().is_none());
    }
}
