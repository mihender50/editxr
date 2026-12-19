# Recovery schema compatibility classifier

`MigrationCoordinator::check_recovery_version` compares the supplied
`SchemaVersion` with `CURRENT_RECOVERY_SCHEMA_VERSION`. Versions are ordered
by major component, then minor component.

Let `current` denote `CURRENT_RECOVERY_SCHEMA_VERSION`, `older` any version
less than `current`, and `newer` any version greater than `current`.

| Supplied version | Result |
| --- | --- |
| `current` | `CompatibilityStatus::Current` |
| `older` | `CompatibilityStatus::Migratable { from: older, to: current }` |
| `newer` | `CompatibilityStatus::Incompatible { version: newer, reason }` |

For a newer version, `reason` is a nonempty recovery-specific diagnostic
naming the supplied version and the supported `current` version.

This method classifies compatibility. `Migratable` identifies the supplied
`from` version and supported `to` version; it does not mean journal bytes
have been migrated, replayed or persisted.

The maintained `cb_recovery_version_compatibility_boundaries` witness checks
that an incompatible result carries the supplied version and a nonempty,
recovery-specific reason containing both versions. It does not guarantee an
exact stable diagnostic sentence.

Sources: [implementation](../../crates/editxr-core/src/migration.rs) and
[version_migration_tests.rs](../../crates/editxr-core/tests/version_migration_tests.rs).
