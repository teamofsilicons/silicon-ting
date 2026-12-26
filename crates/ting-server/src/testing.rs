//! A Postgres database of its own for each test.
use crate::{db::Db, namespaces::Prefixes};
use sqlx::{AssertSqlSafe, Connection, PgConnection};

/// Dropped with everything in it when the test ends.
pub struct TestDatabase {
    db: Db,
    pub url: String,
    server: String,
    name: String,
}
impl TestDatabase {
    /// Without any tables.
    pub async fn empty() -> Self {
        let server = std::env::var("TING_TEST_DATABASE_URL")
            .expect("TING_TEST_DATABASE_URL must name a Postgres for tests, for example the one of deploy/pods/with-postgres.sh");
        let name = format!("ting_{}", uuid::Uuid::new_v4().simple());
        let mut connection = PgConnection::connect(&server).await.unwrap();
        sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
        let mut url = url::Url::parse(&server).unwrap();
        url.set_path(&name);
        let url = url.to_string();
        Self {
            db: Db::new(&url, 5).unwrap(),
            url,
            server,
            name,
        }
    }
    /// As `ting-server migrate` leaves it.
    pub async fn new(prefixes: &Prefixes) -> Self {
        let database = Self::empty().await;
        crate::migrate(&database.db, prefixes).await.unwrap();
        database
    }
}
impl std::ops::Deref for TestDatabase {
    type Target = Db;
    fn deref(&self) -> &Db {
        &self.db
    }
}
impl Drop for TestDatabase {
    fn drop(&mut self) {
        let (server, name) = (self.server.clone(), self.name.clone());
        // `drop` cannot wait inside the runtime of the test.
        let _ = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut connection = PgConnection::connect(&server).await.unwrap();
                let drop = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
                let _ = sqlx::raw_sql(AssertSqlSafe(drop))
                    .execute(&mut connection)
                    .await;
            });
        })
        .join();
    }
}

/// `run!(db, store.send(a, b))` calls a function of the store in a transaction of its own.
macro_rules! run {
    ($db:expr, $($store:ident).+ ( $($arg:expr),* $(,)? )) => {
        transaction!($db, |tx| $($store).+(&mut tx, $($arg),*).await)
    };
}
