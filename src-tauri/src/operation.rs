use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    sync::Mutex,
    time::Instant,
};

use serde::Serialize;
use uuid::Uuid;

use crate::result_model::{ResultColumn, ResultMetadata, ResultSet, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum OperationState {
    Running,
    CancellationRequested,
    Completed,
    Cancelled,
    Failed,
    Unknown,
}

impl OperationState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Cancelled | Self::Failed | Self::Unknown
        )
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OperationStatus {
    pub id: Uuid,
    pub state: OperationState,
    pub result_id: Option<Uuid>,
    pub elapsed_ms: u64,
    pub fetched_rows: usize,
    pub affected_rows: Option<u64>,
    pub message: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResultPage {
    pub result: ResultSet,
    pub start: usize,
    pub next_offset: Option<usize>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SpoolError {
    #[error("Result storage failed: {0}")]
    Io(#[from] io::Error),
    #[error("Could not serialize a result row: {0}")]
    Json(#[from] serde_json::Error),
    #[error("The result is no longer available.")]
    Missing,
}

pub(crate) struct Operation {
    id: Uuid,
    started: Instant,
    record: Mutex<Record>,
    stop: tokio::sync::Notify,
}

struct Record {
    status: OperationStatus,
    result: Option<ResultSpool>,
    stopping: bool,
}

struct ResultSpool {
    columns: Vec<ResultColumn>,
    rows: File,
    index: File,
    length: usize,
    bytes_written: u64,
}

impl ResultSpool {
    fn new(columns: Vec<ResultColumn>) -> io::Result<Self> {
        Ok(Self {
            columns,
            rows: tempfile::tempfile()?,
            index: tempfile::tempfile()?,
            length: 0,
            bytes_written: 0,
        })
    }

    fn append(&mut self, row: &[Value]) -> Result<(), SpoolError> {
        let bytes = serde_json::to_vec(row)?;
        self.rows.seek(SeekFrom::Start(self.bytes_written))?;
        self.rows.write_all(&bytes)?;
        self.rows.write_all(b"\n")?;
        self.index.seek(SeekFrom::Start(self.length as u64 * 8))?;
        self.index.write_all(&self.bytes_written.to_le_bytes())?;
        self.bytes_written += bytes.len() as u64 + 1;
        self.length += 1;
        Ok(())
    }

    fn read(&mut self, start: usize, limit: usize) -> Result<Vec<Vec<Value>>, SpoolError> {
        let count = self.length.saturating_sub(start).min(limit);
        if count == 0 {
            return Ok(Vec::new());
        }
        self.index.seek(SeekFrom::Start(start as u64 * 8))?;
        let mut offset = [0; 8];
        self.index.read_exact(&mut offset)?;
        self.rows
            .seek(SeekFrom::Start(u64::from_le_bytes(offset)))?;
        let mut reader = BufReader::new(&mut self.rows);
        let mut line = Vec::new();
        let mut rows = Vec::with_capacity(count);
        for _ in 0..count {
            line.clear();
            reader.read_until(b'\n', &mut line)?;
            rows.push(serde_json::from_slice(&line)?);
        }
        Ok(rows)
    }
}

impl Operation {
    pub(crate) fn new() -> Self {
        let id = Uuid::new_v4();
        Self {
            id,
            started: Instant::now(),
            stop: tokio::sync::Notify::new(),
            record: Mutex::new(Record {
                status: OperationStatus {
                    id,
                    state: OperationState::Running,
                    result_id: None,
                    elapsed_ms: 0,
                    fetched_rows: 0,
                    affected_rows: None,
                    message: None,
                },
                result: None,
                stopping: false,
            }),
        }
    }

    pub(crate) fn id(&self) -> Uuid {
        self.id
    }

    fn elapsed(&self) -> u64 {
        self.started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
    }

    pub(crate) fn status(&self) -> OperationStatus {
        let mut status = self.record.lock().expect("operation record").status.clone();
        if !status.state.is_terminal() {
            status.elapsed_ms = self.elapsed();
        }
        status
    }

    pub(crate) fn busy(&self) -> bool {
        let record = self.record.lock().expect("operation record");
        !record.status.state.is_terminal() || record.stopping
    }

    pub(crate) fn request_stop(&self) -> bool {
        let mut record = self.record.lock().expect("operation record");
        if record.status.state.is_terminal() || record.stopping {
            return false;
        }
        record.status.state = OperationState::CancellationRequested;
        record.stopping = true;
        self.stop.notify_one();
        true
    }

    pub(crate) fn stop_sent(&self, error: Option<String>) {
        let mut record = self.record.lock().expect("operation record");
        record.stopping = false;
        if !record.status.state.is_terminal() {
            record.status.message = error;
        }
    }

    pub(crate) fn cancellation_requested(&self) -> bool {
        self.status().state == OperationState::CancellationRequested
    }

    pub(crate) async fn wait_for_stop(&self) {
        while !self.cancellation_requested() {
            self.stop.notified().await;
        }
    }

    pub(crate) fn publish(&self, columns: Vec<ResultColumn>) -> Result<(), SpoolError> {
        if columns.is_empty() {
            return Ok(());
        }
        let result = ResultSpool::new(columns)?;
        let mut record = self.record.lock().expect("operation record");
        record.status.result_id = Some(Uuid::new_v4());
        record.result = Some(result);
        Ok(())
    }

    pub(crate) fn append(&self, row: &[Value]) -> Result<(), SpoolError> {
        let mut record = self.record.lock().expect("operation record");
        record
            .result
            .as_mut()
            .ok_or(SpoolError::Missing)?
            .append(row)?;
        record.status.fetched_rows += 1;
        Ok(())
    }

    pub(crate) fn update_columns(&self, columns: Vec<ResultColumn>) {
        if let Some(result) = self.record.lock().expect("operation record").result.as_mut() {
            result.columns = columns;
        }
    }

    pub(crate) fn set_progress(&self, rows: usize) {
        self.record.lock().expect("operation record").status.fetched_rows = rows;
    }

    pub(crate) fn discard_result(&self) {
        let mut record = self.record.lock().expect("operation record");
        record.status.result_id = None;
        record.status.fetched_rows = 0;
        record.result = None;
    }

    pub(crate) fn finish(
        &self,
        state: OperationState,
        affected: Option<u64>,
        message: Option<String>,
    ) {
        let mut record = self.record.lock().expect("operation record");
        record.status.state = state;
        record.status.elapsed_ms = self.elapsed();
        record.status.affected_rows = affected;
        record.status.message = message;
    }

    pub(crate) fn page(
        &self,
        result: Uuid,
        start: usize,
        limit: usize,
    ) -> Result<ResultPage, SpoolError> {
        let mut record = self.record.lock().expect("operation record");
        if record.status.result_id != Some(result) {
            return Err(SpoolError::Missing);
        }
        let elapsed_ms = record.status.elapsed_ms;
        let spool = record.result.as_mut().ok_or(SpoolError::Missing)?;
        let rows = spool.read(start, limit.clamp(1, 1_000))?;
        let end = start.saturating_add(rows.len());
        Ok(ResultPage {
            result: ResultSet {
                columns: spool.columns.clone(),
                metadata: ResultMetadata {
                    row_count: rows.len(),
                    elapsed_ms: Some(elapsed_ms.into()),
                    operation_id: Some(self.id.to_string()),
                    notice: None,
                },
                rows,
            },
            start,
            next_offset: (end < spool.length).then_some(end),
        })
    }
}
