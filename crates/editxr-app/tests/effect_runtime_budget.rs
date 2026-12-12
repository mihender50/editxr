//! Cross-module runtime byte credits (editxr #434, F-053 G8).
#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::fs;
use std::path::{Path, PathBuf};

use editxr_app::effect_executor::{
    admit_effect_completion_payload, apply_with_runtime_budget, read_file_bytes_up_to_reserved,
    EffectOutcome,
};
use editxr_core::effect::Effect;
use editxr_core::runtime_budget::{BudgetLimits, BudgetPool, ByteBudget, MAX_POOL_BYTES};

// traceability: F-053-UBI-02 - effect/completion payload admission against the shared budget (#434)
#[test]
fn app_admits_effect_completion_bytes_against_shared_budget() {
    let budget = ByteBudget::with_limits(BudgetLimits {
        effect_completion_bytes: 64,
        projection_cache_bytes: MAX_POOL_BYTES,
    })
    .expect("accepted limits");

    let payload_len = 37;
    let reservation = admit_effect_completion_payload(&budget, payload_len)
        .expect("tight pool should admit a small payload");

    assert_eq!(
        budget.used(BudgetPool::EffectCompletion),
        payload_len,
        "editxr-app must route retained effect bytes through the shared ByteBudget"
    );

    drop(reservation);
    assert_eq!(budget.used(BudgetPool::EffectCompletion), 0);
}

struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn new(label: &str) -> Self {
        let path = crate::test_tmp::temp_dir().join(format!(
            "editxr-effect-budget-{label}-{}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create scratch dir");
        Self { path }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

// traceability: F-053-UBI-02 - ReadFile through the budget retains effect/completion credit (#434)
#[test]
fn read_file_effect_through_budget_retains_effect_completion_credit() {
    let dir = ScratchDir::new("read-credit");
    let path = dir.join("payload.txt");
    let contents = b"cross-module byte credit witness\n";
    fs::write(&path, contents).expect("seed file");

    let budget = ByteBudget::with_limits(BudgetLimits {
        effect_completion_bytes: 256,
        projection_cache_bytes: MAX_POOL_BYTES,
    })
    .expect("accepted limits");

    let outcome = apply_with_runtime_budget(&Effect::ReadFile(path.clone()), &budget)
        .expect("read with budget must succeed");

    let EffectOutcome::ReadWithCredit {
        path: read_path,
        payload,
    } = outcome
    else {
        panic!("expected ReadWithCredit, got {outcome:?}");
    };
    assert_eq!(read_path.as_path(), Path::new(&path));
    assert_eq!(payload.as_slice(), contents);
    assert_eq!(
        budget.used(BudgetPool::EffectCompletion),
        contents.len(),
        "ReadFile must charge the shared effect pool before retaining bytes"
    );

    drop(payload);
    assert_eq!(budget.used(BudgetPool::EffectCompletion), 0);
}

// traceability: F-053-UBI-02 - zero-byte ReadFile under budget (#434)
#[test]
fn read_file_empty_payload_through_budget_succeeds_without_credit_charge() {
    let dir = ScratchDir::new("read-empty");
    let path = dir.join("empty.txt");
    fs::write(&path, []).expect("seed empty file");

    let budget = ByteBudget::with_limits(BudgetLimits {
        effect_completion_bytes: 64,
        projection_cache_bytes: MAX_POOL_BYTES,
    })
    .expect("accepted limits");

    let outcome = apply_with_runtime_budget(&Effect::ReadFile(path.clone()), &budget)
        .expect("empty ReadFile must succeed under budget");

    let EffectOutcome::ReadWithCredit { payload, .. } = outcome else {
        panic!("expected ReadWithCredit, got {outcome:?}");
    };
    assert!(payload.is_empty());
    assert_eq!(
        budget.used(BudgetPool::EffectCompletion),
        0,
        "zero-byte payload must not charge the effect pool"
    );
}

// traceability: F-053-UBI-02 - reserve-before-read refusal (#434)
#[test]
fn read_file_refused_when_budget_smaller_than_on_disk_payload() {
    let dir = ScratchDir::new("read-refused");
    let path = dir.join("large.txt");
    let contents = vec![b'x'; 128];
    fs::write(&path, &contents).expect("seed file");

    let budget = ByteBudget::with_limits(BudgetLimits {
        effect_completion_bytes: 32,
        projection_cache_bytes: MAX_POOL_BYTES,
    })
    .expect("accepted limits");

    let err = apply_with_runtime_budget(&Effect::ReadFile(path), &budget)
        .expect_err("budget must refuse before retaining payload bytes");
    assert!(
        matches!(err, editxr_app::error::AppError::Unsupported(_)),
        "expected Unsupported budget refusal, got {err:?}"
    );
    assert_eq!(
        budget.used(BudgetPool::EffectCompletion),
        0,
        "refused read must not charge the effect pool"
    );
}

// traceability: F-053-UBI-02 - growth-after-stat bounded read (#458)
#[test]
fn read_file_bounded_refuses_when_on_disk_exceeds_reserved_length() {
    let dir = ScratchDir::new("read-growth");
    let path = dir.join("grew.txt");
    let contents = vec![b'a'; 96];
    fs::write(&path, &contents).expect("seed file");

    let err = read_file_bytes_up_to_reserved(&path, 64)
        .expect_err("read must refuse when more bytes exist than reserved length");
    assert!(
        matches!(err, editxr_app::error::AppError::Unsupported(_)),
        "expected Unsupported growth refusal, got {err:?}"
    );
}
