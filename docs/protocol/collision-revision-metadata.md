# Stale collision revision metadata

Checked base: `e6ebc082cabc3549423e25a6e8359db8c81088e1`.
This reference covers the stale-revision branch of `CollisionArbitrator::arbitrate_transaction`
in [`collision.rs`](../../crates/editxr-ipc/src/collision.rs).

The branch requires an agent request (`is_human = false`), no active dirty-file
conflict, matching `workspace_id` and `active_workspace`, and
`expected_rev != current_rev`. Human requests return before this branch.
Dirty-file conflicts and workspace mismatches also return before this branch.

The branch selects IDs from `modified_since_expected` that occur in `target_blocks`.
If this intersection is nonempty, it returns `ApplicationErrorCode::RevisionConflict`
with a structured `ProtocolError.data` object:

| Data field | Meaning | Example |
| --- | --- | --- |
| `expected_revision` | Requested `expected_rev` | `3` |
| `actual_revision` | Current `current_rev` | `7` |
| `conflicting_blocks` | Changed IDs that are also targets | The set `{a, b}` |

The example uses unique IDs in each input list: targets `[untouched, a, b]`,
modified `[unrelated, b, a]`, expected revision 3 and current revision 7.
The conflicting IDs are precisely a and b; untouched and unrelated are absent.
This reference makes no public ordering or duplicate-input guarantee.

With no overlap, the stale branch returns no error and arbitration continues
to later checks. This does not promise overall acceptance: a soft claim can
still reject the request. Permission checks, claim arbitration rules, and
UI/provider execution are outside this reference.

At the checked base, `scenario_collision_conflict_reports_changed_ids` in
[`collision_integration.rs`](../../crates/editxr-ipc/tests/collision_integration.rs)
checks the exact structured object for one target and one changed ID at revisions
0 and 1. It does not prove the multi-target example; that example follows source inspection.
