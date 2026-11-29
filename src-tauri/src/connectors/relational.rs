use crate::{
    catalog::{BrowseSpec, ColumnDetail, CompletionTable, ObjectDetail, ObjectRef},
    domain::{ConnectionConfig, ConnectionProfile},
    operation::{Operation, SpoolError},
    row_edits::RowChange,
    session::TransactionPhase,
};

use super::{mysql, sqlserver};

#[derive(Debug, thiserror::Error)]
pub(crate) enum RemoteError {
    #[error("{0}")]
    Failed(String),
    #[error("The database cancelled the query.")]
    Cancelled,
    #[error("SQL Server completed the request before Stop; the result is unavailable.")]
    CompletedBeforeStop,
    #[error("The database operation outcome is uncertain: {0}")]
    Unknown(String),
    #[error("The row changed or no longer exists. Refresh it before applying edits.")]
    Conflict,
}

impl From<SpoolError> for RemoteError {
    fn from(error: SpoolError) -> Self {
        Self::Failed(error.to_string())
    }
}

pub(crate) fn supported(config: &ConnectionConfig) -> bool {
    matches!(
        config,
        ConnectionConfig::Mysql { .. }
            | ConnectionConfig::Mariadb { .. }
            | ConnectionConfig::Sqlserver { .. }
    )
}

pub(crate) enum Client {
    Mysql(mysql::Client),
    Sqlserver(sqlserver::Client),
}

// Both drivers expose the same workspace contract, with engine-specific SQL
// and protocol behavior kept in the individual connectors.
macro_rules! methods {
    ($(fn $name:ident($($argument:ident: $argument_type:ty),*) -> $result:ty;)*) => {$(
        pub(crate) async fn $name(&mut self, $($argument: $argument_type),*) -> Result<$result, RemoteError> {
            match self {
                Self::Mysql(client) => client.$name($($argument),*).await,
                Self::Sqlserver(client) => client.$name($($argument),*).await,
            }
        }
    )*};
}

impl Client {
    pub(crate) async fn open(
        profile: &ConnectionProfile,
        password: Option<&str>,
    ) -> Result<Self, RemoteError> {
        match &profile.config {
            ConnectionConfig::Mysql { .. } | ConnectionConfig::Mariadb { .. } => {
                mysql::open(profile, password).await.map(Self::Mysql)
            }
            ConnectionConfig::Sqlserver { .. } => sqlserver::open(profile, password)
                .await
                .map(Self::Sqlserver),
            _ => Err(RemoteError::Failed(
                "This connection is not a supported relational server.".into(),
            )),
        }
    }

    pub(crate) async fn begin(&mut self) -> Result<(), RemoteError> {
        match self {
            Self::Mysql(client) => client.command("START TRANSACTION").await,
            Self::Sqlserver(client) => client.command("BEGIN TRANSACTION").await,
        }
    }

    pub(crate) async fn savepoint(&mut self) -> Result<(), RemoteError> {
        match self {
            Self::Mysql(client) => client.command("SAVEPOINT dbverse_row_edits").await,
            Self::Sqlserver(client) => client.command("SAVE TRANSACTION dbverse_row_edits").await,
        }
    }

    pub(crate) async fn release_savepoint(&mut self) -> Result<(), RemoteError> {
        match self {
            Self::Mysql(client) => client.command("RELEASE SAVEPOINT dbverse_row_edits").await,
            Self::Sqlserver(_) => Ok(()),
        }
    }

    pub(crate) async fn rollback_savepoint(&mut self) -> Result<(), RemoteError> {
        match self {
            Self::Mysql(client) => {
                client
                    .command("ROLLBACK TO SAVEPOINT dbverse_row_edits")
                    .await?;
                client.command("RELEASE SAVEPOINT dbverse_row_edits").await
            }
            Self::Sqlserver(client) => {
                client
                    .command("ROLLBACK TRANSACTION dbverse_row_edits")
                    .await
            }
        }
    }

    pub(crate) async fn lock_import_target(
        &mut self,
        object: &ObjectRef,
    ) -> Result<(), RemoteError> {
        match self {
            Self::Mysql(client) => client.lock_import_target(object).await,
            Self::Sqlserver(_) => Ok(()),
        }
    }

    methods! {
        fn run(sql: &str, operation: &Operation) -> Option<u64>;
        fn command(sql: &str) -> ();
        fn transaction_phase() -> TransactionPhase;
        fn list_objects() -> Vec<ObjectRef>;
        fn completions() -> Vec<CompletionTable>;
        fn describe(object: &ObjectRef) -> ObjectDetail;
        fn preview(spec: &BrowseSpec, operation: &Operation) -> ();
        fn edit_rows(object: &ObjectRef, changes: Vec<RowChange>) -> u64;
        fn insert_csv_row(object: &ObjectRef, columns: &[&ColumnDetail], values: &[Option<String>]) -> ();
    }
}
