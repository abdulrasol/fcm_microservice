//! The part of the `sqlx` API this service uses, on top of Cloudflare D1.
//!
//! The Worker build aliases this crate as `sqlx`, so every query of the service
//! is written once: the native build runs it on SQLite, the Worker on D1.
//!
//! D1 has no interactive transaction. A [`Transaction`] therefore collects its
//! writes and sends them as one atomic batch on `commit`. Two rules follow, and
//! both hold on SQLite too:
//!
//! - a read inside a transaction comes before its first write (enforced here);
//! - `rows_affected` and `last_insert_rowid` are read after `commit`.
//!
//! Isolation between requests comes from the write locks of the service, which
//! runs as a single Durable Object.
#![cfg(target_arch = "wasm32")]

use serde_json::Value;
use std::future::Future;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use worker::send::SendFuture;
use worker::wasm_bindgen::JsValue;
use worker::{D1Database, D1PreparedStatement, D1Result};

type BoxFuture<'e, T> = Pin<Box<dyn Future<Output = T> + Send + 'e>>;

/// A database failure.
#[derive(Debug, Clone)]
pub enum Error {
    /// D1 refused the statement.
    Database(String),
    /// The query returned no row where one was required.
    RowNotFound,
    /// A column is missing or has another type.
    Decode(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Database(message) => write!(formatter, "error returned from D1: {message}"),
            Error::RowNotFound => write!(formatter, "no rows returned by the query"),
            Error::Decode(message) => write!(formatter, "could not decode a column: {message}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<worker::Error> for Error {
    fn from(error: worker::Error) -> Self {
        Error::Database(error.to_string())
    }
}

/// One bound value.
#[derive(Clone, Debug)]
pub enum Argument {
    Null,
    Integer(i64),
    Text(String),
}

impl Argument {
    fn to_js(&self) -> JsValue {
        match self {
            Argument::Null => JsValue::NULL,
            // Ids, versions and epoch seconds are far below 2^53.
            Argument::Integer(value) => JsValue::from_f64(*value as f64),
            Argument::Text(value) => JsValue::from_str(value),
        }
    }
}

impl From<&str> for Argument {
    fn from(value: &str) -> Self {
        Argument::Text(value.to_string())
    }
}
impl From<String> for Argument {
    fn from(value: String) -> Self {
        Argument::Text(value)
    }
}
impl From<&String> for Argument {
    fn from(value: &String) -> Self {
        Argument::Text(value.clone())
    }
}
impl From<i64> for Argument {
    fn from(value: i64) -> Self {
        Argument::Integer(value)
    }
}
impl From<bool> for Argument {
    fn from(value: bool) -> Self {
        Argument::Integer(i64::from(value))
    }
}
impl<T: Into<Argument>> From<Option<T>> for Argument {
    fn from(value: Option<T>) -> Self {
        value.map_or(Argument::Null, Into::into)
    }
}
impl<'a, T> From<&'a Option<T>> for Argument
where
    &'a T: Into<Argument>,
{
    fn from(value: &'a Option<T>) -> Self {
        value.as_ref().map_or(Argument::Null, Into::into)
    }
}

/// A statement with its bound values.
#[derive(Clone, Debug)]
pub struct Statement {
    sql: String,
    arguments: Vec<Argument>,
}

impl Statement {
    fn prepare(&self, database: &D1Database) -> Result<D1PreparedStatement, Error> {
        let values: Vec<JsValue> = self.arguments.iter().map(Argument::to_js).collect();
        Ok(database.prepare(&self.sql).bind(&values)?)
    }
}

/// One row, addressed by column name.
#[derive(Clone, Debug)]
pub struct D1Row(serde_json::Map<String, Value>);

/// A type a column can be read as.
pub trait Decode: Sized {
    fn decode(value: Option<&Value>) -> Result<Self, String>;
}

impl Decode for i64 {
    fn decode(value: Option<&Value>) -> Result<Self, String> {
        match value {
            Some(Value::Number(number)) => number
                .as_i64()
                .or_else(|| {
                    number
                        .as_f64()
                        .filter(|float| float.fract() == 0.0)
                        .map(|float| float as i64)
                })
                .ok_or_else(|| "the value is not an integer".to_string()),
            _ => Err("the value is not an integer".to_string()),
        }
    }
}

impl Decode for String {
    fn decode(value: Option<&Value>) -> Result<Self, String> {
        match value {
            Some(Value::String(text)) => Ok(text.clone()),
            _ => Err("the value is not a text".to_string()),
        }
    }
}

impl<T: Decode> Decode for Option<T> {
    fn decode(value: Option<&Value>) -> Result<Self, String> {
        match value {
            None | Some(Value::Null) => Ok(None),
            present => T::decode(present).map(Some),
        }
    }
}

/// Reads the columns of a row, like `sqlx::Row`.
pub trait Row {
    fn try_get<T: Decode, I: AsRef<str>>(&self, column: I) -> Result<T, Error>;

    /// Reads a column that must be there. A mismatch is a bug in the query.
    fn get<T: Decode, I: AsRef<str>>(&self, column: I) -> T {
        match self.try_get(column) {
            Ok(value) => value,
            Err(error) => panic!("{error}"),
        }
    }
}

impl Row for D1Row {
    fn try_get<T: Decode, I: AsRef<str>>(&self, column: I) -> Result<T, Error> {
        let column = column.as_ref();
        let value = self
            .0
            .get(column)
            .ok_or_else(|| Error::Decode(format!("no column '{column}'")))?;
        T::decode(Some(value)).map_err(|reason| Error::Decode(format!("'{column}': {reason}")))
    }
}

/// Builds a struct from a row.
pub trait FromRow: Sized {
    fn from_row(row: &D1Row) -> Result<Self, Error>;
}

#[derive(Default)]
struct Meta {
    changes: u64,
    last_row_id: i64,
}

/// The outcome of a write. Inside a transaction it is known after `commit`.
#[derive(Clone)]
pub struct QueryResult(Arc<Mutex<Option<Meta>>>);

impl QueryResult {
    fn pending() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }

    fn resolve(&self, result: &D1Result) -> Result<(), Error> {
        let meta = result.meta()?;
        let meta = meta.map_or_else(Meta::default, |meta| Meta {
            changes: meta.changes.unwrap_or(0) as u64,
            last_row_id: meta.last_row_id.unwrap_or(0),
        });
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(meta);
        Ok(())
    }

    fn read<T>(&self, field: impl Fn(&Meta) -> T) -> T {
        let meta = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match meta.as_ref() {
            Some(meta) => field(meta),
            None => panic!("the result of a write was read before its transaction committed"),
        }
    }

    pub fn rows_affected(&self) -> u64 {
        self.read(|meta| meta.changes)
    }

    pub fn last_insert_rowid(&self) -> i64 {
        self.read(|meta| meta.last_row_id)
    }
}

fn check(result: &D1Result) -> Result<(), Error> {
    if result.success() {
        Ok(())
    } else {
        Err(Error::Database(
            result.error().unwrap_or_else(|| "unknown error".to_string()),
        ))
    }
}

/// The database handle, named after the pool it stands in for.
#[derive(Clone)]
pub struct SqlitePool(Arc<D1Database>);

impl SqlitePool {
    pub fn new(database: D1Database) -> Self {
        Self(Arc::new(database))
    }

    /// Starts a transaction whose writes are sent together on `commit`.
    pub async fn begin(&self) -> Result<Transaction, Error> {
        Ok(Transaction(SqliteConnection {
            pool: self.clone(),
            writes: Vec::new(),
        }))
    }

    async fn rows(&self, statement: Statement) -> Result<Vec<D1Row>, Error> {
        SendFuture::new(async move {
            let result = statement.prepare(&self.0)?.all().await?;
            check(&result)?;
            let rows: Vec<Value> = result.results()?;
            Ok(rows
                .into_iter()
                .filter_map(|row| match row {
                    Value::Object(columns) => Some(D1Row(columns)),
                    _ => None,
                })
                .collect())
        })
        .await
    }

    async fn write(&self, statement: Statement) -> Result<QueryResult, Error> {
        SendFuture::new(async move {
            let result = statement.prepare(&self.0)?.run().await?;
            check(&result)?;
            let outcome = QueryResult::pending();
            outcome.resolve(&result)?;
            Ok(outcome)
        })
        .await
    }
}

/// The connection of a transaction: the writes that wait for the commit.
pub struct SqliteConnection {
    pool: SqlitePool,
    writes: Vec<(Statement, QueryResult)>,
}

/// A group of writes that D1 applies completely or not at all.
pub struct Transaction(SqliteConnection);

impl Deref for Transaction {
    type Target = SqliteConnection;
    fn deref(&self) -> &SqliteConnection {
        &self.0
    }
}
impl DerefMut for Transaction {
    fn deref_mut(&mut self) -> &mut SqliteConnection {
        &mut self.0
    }
}

impl Transaction {
    pub async fn commit(self) -> Result<(), Error> {
        let SqliteConnection { pool, writes } = self.0;
        if writes.is_empty() {
            return Ok(());
        }
        SendFuture::new(async move {
            let statements = writes
                .iter()
                .map(|(statement, _)| statement.prepare(&pool.0))
                .collect::<Result<Vec<_>, _>>()?;
            let results = pool.0.batch(statements).await?;
            if results.len() != writes.len() {
                return Err(Error::Database(
                    "the batch returned an unexpected number of results".to_string(),
                ));
            }
            for (result, (_, outcome)) in results.iter().zip(&writes) {
                check(result)?;
                outcome.resolve(result)?;
            }
            Ok(())
        })
        .await
    }

    /// Nothing was sent yet, so there is nothing to undo.
    pub async fn rollback(self) -> Result<(), Error> {
        Ok(())
    }
}

/// The database of an [`Executor`].
pub struct Sqlite;

/// Something a query runs on: the pool, or an open transaction.
pub trait Executor<'e>: Send + Sized {
    type Database;
    fn run_rows(self, statement: Statement) -> BoxFuture<'e, Result<Vec<D1Row>, Error>>;
    fn run_write(self, statement: Statement) -> BoxFuture<'e, Result<QueryResult, Error>>;
}

impl<'e> Executor<'e> for &'e SqlitePool {
    type Database = Sqlite;
    fn run_rows(self, statement: Statement) -> BoxFuture<'e, Result<Vec<D1Row>, Error>> {
        Box::pin(self.rows(statement))
    }
    fn run_write(self, statement: Statement) -> BoxFuture<'e, Result<QueryResult, Error>> {
        Box::pin(self.write(statement))
    }
}

impl<'e> Executor<'e> for &'e mut SqliteConnection {
    type Database = Sqlite;
    fn run_rows(self, statement: Statement) -> BoxFuture<'e, Result<Vec<D1Row>, Error>> {
        Box::pin(async move {
            if !self.writes.is_empty() {
                return Err(Error::Database(
                    "a transaction must read before its first write".to_string(),
                ));
            }
            self.pool.rows(statement).await
        })
    }
    fn run_write(self, statement: Statement) -> BoxFuture<'e, Result<QueryResult, Error>> {
        let outcome = QueryResult::pending();
        self.writes.push((statement, outcome.clone()));
        Box::pin(std::future::ready(Ok(outcome)))
    }
}

/// A query whose rows are read by name.
pub struct Query(Statement);

/// A query that returns the only column of each row.
pub struct QueryScalar<T>(Statement, PhantomData<fn() -> T>);

/// A query that returns a struct for each row.
pub struct QueryAs<T>(Statement, PhantomData<fn() -> T>);

fn statement(sql: &str) -> Statement {
    Statement {
        sql: sql.to_string(),
        arguments: Vec::new(),
    }
}

pub fn query(sql: &str) -> Query {
    Query(statement(sql))
}

pub fn query_scalar<T: Decode>(sql: &str) -> QueryScalar<T> {
    QueryScalar(statement(sql), PhantomData)
}

pub fn query_as<T: FromRow>(sql: &str) -> QueryAs<T> {
    QueryAs(statement(sql), PhantomData)
}

impl Query {
    pub fn bind(mut self, value: impl Into<Argument>) -> Self {
        self.0.arguments.push(value.into());
        self
    }

    pub async fn execute<'e>(self, executor: impl Executor<'e>) -> Result<QueryResult, Error> {
        executor.run_write(self.0).await
    }

    pub async fn fetch_all<'e>(self, executor: impl Executor<'e>) -> Result<Vec<D1Row>, Error> {
        executor.run_rows(self.0).await
    }

    pub async fn fetch_optional<'e>(
        self,
        executor: impl Executor<'e>,
    ) -> Result<Option<D1Row>, Error> {
        Ok(self.fetch_all(executor).await?.into_iter().next())
    }

    pub async fn fetch_one<'e>(self, executor: impl Executor<'e>) -> Result<D1Row, Error> {
        self.fetch_optional(executor).await?.ok_or(Error::RowNotFound)
    }
}

fn scalar<T: Decode>(row: D1Row) -> Result<T, Error> {
    T::decode(row.0.values().next()).map_err(Error::Decode)
}

impl<T: Decode> QueryScalar<T> {
    pub fn bind(mut self, value: impl Into<Argument>) -> Self {
        self.0.arguments.push(value.into());
        self
    }

    pub async fn fetch_all<'e>(self, executor: impl Executor<'e>) -> Result<Vec<T>, Error> {
        let rows = executor.run_rows(self.0).await?;
        rows.into_iter().map(scalar).collect()
    }

    pub async fn fetch_optional<'e>(self, executor: impl Executor<'e>) -> Result<Option<T>, Error> {
        let rows = executor.run_rows(self.0).await?;
        rows.into_iter().next().map(scalar).transpose()
    }

    pub async fn fetch_one<'e>(self, executor: impl Executor<'e>) -> Result<T, Error> {
        self.fetch_optional(executor).await?.ok_or(Error::RowNotFound)
    }
}

impl<T: FromRow> QueryAs<T> {
    pub fn bind(mut self, value: impl Into<Argument>) -> Self {
        self.0.arguments.push(value.into());
        self
    }

    pub async fn fetch_all<'e>(self, executor: impl Executor<'e>) -> Result<Vec<T>, Error> {
        let rows = executor.run_rows(self.0).await?;
        rows.iter().map(T::from_row).collect()
    }

    pub async fn fetch_optional<'e>(self, executor: impl Executor<'e>) -> Result<Option<T>, Error> {
        let rows = executor.run_rows(self.0).await?;
        rows.first().map(T::from_row).transpose()
    }
}

/// Builds a statement piece by piece.
pub struct QueryBuilder<DB = Sqlite>(Statement, PhantomData<fn() -> DB>);

impl<DB> QueryBuilder<DB> {
    pub fn new(sql: &str) -> Self {
        Self(statement(sql), PhantomData)
    }

    pub fn push(&mut self, sql: impl std::fmt::Display) -> &mut Self {
        self.0.sql.push_str(&sql.to_string());
        self
    }

    pub fn push_bind(&mut self, value: impl Into<Argument>) -> &mut Self {
        self.0.sql.push('?');
        self.0.arguments.push(value.into());
        self
    }

    pub fn separated<'a>(&'a mut self, separator: &'static str) -> Separated<'a, DB> {
        Separated {
            builder: self,
            separator,
            first: true,
        }
    }

    pub fn build(&mut self) -> Query {
        Query(self.0.clone())
    }

    pub fn build_query_scalar<T: Decode>(&mut self) -> QueryScalar<T> {
        QueryScalar(self.0.clone(), PhantomData)
    }
}

/// Pushes values with a separator between them.
pub struct Separated<'a, DB> {
    builder: &'a mut QueryBuilder<DB>,
    separator: &'static str,
    first: bool,
}

impl<DB> Separated<'_, DB> {
    pub fn push_bind(&mut self, value: impl Into<Argument>) -> &mut Self {
        if !self.first {
            self.builder.push(self.separator);
        }
        self.first = false;
        self.builder.push_bind(value);
        self
    }
}

/// The names the service imports from `sqlx::sqlite`.
pub mod sqlite {
    pub use super::{D1Row as SqliteRow, Sqlite};
}
