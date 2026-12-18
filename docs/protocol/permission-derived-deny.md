# Permission profiles: derived denial

`AgentPermissionProfile::intersect` computes the effective profile from two inputs.
In [permission.rs](../../crates/editxr-ipc/src/permission.rs), `ScopeRule::intersect`
intersects read and mutation scopes; explicit path lists retain their common paths.
An empty intersection becomes `Deny`, even when neither input scope is `Deny`.

The profile combines `propose_transaction`, `navigate_human_ui`, `read_git` and
`request_external_execution` with boolean AND. Its exceptional flag is:

```text
effective.propose_only = left.propose_only OR right.propose_only
                        OR (effective.mutate_document == Deny)
```

Both examples below start with `propose_only=false` in both profiles. Paths are
literal entries in `Explicit` mutation scopes; the table applies in either order.

| Left mutation paths | Right mutation paths | Effective mutation scope | Effective propose_only |
| --- | --- | --- | --- |
| `/virtual/work/doc.md` | `/virtual/work/sibling.md` | `Deny` | `true` |
| `/virtual/work/doc.md` | `/virtual/work/doc.md`, `/virtual/work/sibling.md` | `Explicit([/virtual/work/doc.md])` | `false` |

The disjoint case denies direct mutation of both paths. In the overlapping case,
`permits(MutateDocument, ...)` permits the common path and denies the sibling:
it requires both `!propose_only` and permission under the effective mutation scope.
An input with `propose_only=true` would still prevent direct mutation after overlap.

`propose_only` does not grant `ProposeTransaction`. That operation separately
requires effective `propose_transaction=true` and permission for the target under
the effective **read** scope, using the supplied active-document/workspace context.

The existing witness
[`pdd_disjoint_explicit_profiles_derive_propose_only_in_both_orders`](../../crates/editxr-ipc/tests/permission_scope_intersection_tests.rs)
checks both operand orders, derived denial and the overlapping positive control.
These are local profile-algebra checks with virtual paths. They do not demonstrate
authenticated transport, provider execution or the complete authorization policy.
