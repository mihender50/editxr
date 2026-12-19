# Headless completion result contract

`ClaudeCodeAdapter::normalize_task_completion` normalizes supplied completion
fields into a `NormalizedTaskResult`. Its two independent axes are:

- `success` is true exactly when `exit_code == Some(0)`.
- `is_degraded` is true when structured JSON is missing or fails parsing.
  Valid JSON yields `structured_data = Some(parsed_value)` and is not degraded;
  missing or malformed JSON yields `structured_data = None`.

Each table cell is **success / is_degraded**:

| Exit code | Missing JSON | Valid JSON | Malformed JSON |
| --- | --- | --- | --- |
| `Some(0)` | true / true | true / false | true / true |
| `Some(7)` | false / true | false / false | false / true |
| `None` | false / true | false / false | false / true |

Thus exit zero with malformed JSON is successful and degraded; exit seven with
valid JSON is unsuccessful and not degraded. JSON validity does not change
process success, and a nonzero or absent exit code does not itself cause degradation.

The result preserves the supplied task id, exit code and raw output. It clones
the adapter's active session into `vendor_session` (or retains `None` if no
session is active). Each call appends a clone of the complete returned result to
`task_history`, preserving call order and earlier entries.

Implementation: [`claude.rs`](../../crates/editxr-ipc/src/claude.rs),
`ClaudeCodeAdapter::normalize_task_completion`.
Local witness: [`claude_integration.rs`](../../crates/editxr-ipc/tests/claude_integration.rs),
`claude_headless_task_normalization`.

The matrix witness injects completion fields into a local adapter. Its executable
path is inert constructor metadata: the matrix does not launch a provider and is
not evidence of end-to-end process execution. Its corrupted-result and history
controls check for a panic; they do not pin the diagnostic to a rejection stage.
