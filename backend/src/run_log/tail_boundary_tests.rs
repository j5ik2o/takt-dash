use super::*;

#[test]
fn body_tail_keeps_the_initial_head_omission_when_the_boundary_spans_batches() {
  let root = tempfile::tempdir().unwrap();
  let logs = root.path().join("logs");
  std::fs::create_dir(&logs).unwrap();
  let mut body = vec![b'x'; 400];
  body[399] = b'\n';
  let row = serde_json::json!({"type":"step_start","step":"after-boundary"});
  body.extend_from_slice(row.to_string().as_bytes());
  body.resize(511, b' ');
  body.push(b'\n');
  std::fs::write(logs.join("session.jsonl"), body).unwrap();

  let tail_bytes = 256;
  let first_budget = 16;
  let mut reader =
    RunLogReader::with_initial_read(root.path().into(), root.path().into(), InitialRead::Tail(tail_bytes));
  reader.begin_input_batch(None);
  reader.input_budget = first_budget;
  let prefix = reader.read_body_log(root.path());
  assert!(prefix.records.is_empty(), "the budget cannot reach the complete record");
  assert!(reader.end_input_batch());

  reader.begin_input_batch(None);
  // Allow the unread part of the tail and its preceding boundary byte.
  reader.input_budget = tail_bytes + 1 - first_budget;
  let resumed = reader.read_body_log(root.path());
  assert!(reader.end_input_batch());
  assert_eq!(resumed.records.iter().map(|row| &row["step"]).collect::<Vec<_>>(), [&row["step"]]);
  assert!(prefix.skipped_head || resumed.skipped_head, "partial tail discovery must still identify the omitted head");
  assert_eq!(
    (prefix.skipped + resumed.skipped, prefix.skipped_after_start + resumed.skipped_after_start),
    (0, 0),
    "a partial starting line below the size limit is already accounted for by the missing head"
  );
}
