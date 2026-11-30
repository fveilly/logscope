//! Acceptation M1 : plusieurs processus débitent le même budget sans perte ni double débit.
//!
//! Le test parent relance ce même binaire de test en mode « worker » (variable
//! d'environnement), ce qui donne de vrais processus distincts sur toutes les plateformes.

use std::path::Path;
use std::process::{Child, Command};

use logscope_model::{Error, InvestigationId};
use logscope_registry::{NewInvestigation, Registry};

const WORKER_ENV: &str = "LOGSCOPE_REGISTRY_TEST_WORKER";
const WORKERS: usize = 4;
const DEBITS_PER_WORKER: usize = 40;

/// Point d'entrée des processus enfants ; ne fait rien dans une exécution normale.
#[test]
fn worker_debit() {
    let Ok(spec) = std::env::var(WORKER_ENV) else {
        return;
    };
    let mut parts = spec.split('|');
    let db = parts.next().unwrap();
    let investigation: InvestigationId = parts.next().unwrap().parse().unwrap();
    let worker: usize = parts.next().unwrap().parse().unwrap();
    let tokens: u64 = parts.next().unwrap().parse().unwrap();
    let mut registry = Registry::open(Path::new(db)).unwrap();
    let mut refused = 0;
    for i in 0..DEBITS_PER_WORKER {
        let call_id = format!("w{worker}-c{i}");
        for _attempt in 0..2 {
            // Le second essai rejoue le même call_id : il ne doit jamais compter deux fois.
            match registry.debit_budget(&investigation, &call_id, tokens, 1) {
                Ok(_) => {}
                Err(Error::BudgetExhausted { .. }) => refused += 1,
                Err(other) => panic!("unexpected error: {other}"),
            }
        }
    }
    eprintln!("worker {worker} refused {refused}");
}

fn spawn_workers(db: &Path, investigation: &InvestigationId, tokens: u64) -> Vec<Child> {
    let exe = std::env::current_exe().unwrap();
    (0..WORKERS)
        .map(|worker| {
            Command::new(&exe)
                .args([
                    "--exact",
                    "worker_debit",
                    "--nocapture",
                    "--test-threads",
                    "1",
                ])
                .env(
                    WORKER_ENV,
                    format!("{}|{}|{worker}|{tokens}", db.display(), investigation),
                )
                .spawn()
                .unwrap()
        })
        .collect()
}

fn wait_all(children: Vec<Child>) {
    for mut child in children {
        let status = child.wait().unwrap();
        assert!(status.success(), "worker failed: {status}");
    }
}

#[test]
fn concurrent_processes_debit_without_loss_or_double_count() {
    let dir = tempfile::tempdir().unwrap();
    let mut registry = Registry::open_in(dir.path()).unwrap();
    let inv = registry
        .create_investigation(NewInvestigation {
            project_root: "/p".into(),
            goal: None,
            soft_budget_tokens: 1_000,
            hard_budget_tokens: None,
        })
        .unwrap();
    wait_all(spawn_workers(registry.path(), &inv.id, 7));
    let state = registry.budget(&inv.id).unwrap();
    let expected = (WORKERS * DEBITS_PER_WORKER) as u64;
    assert_eq!(state.debits, expected);
    assert_eq!(state.used_estimated_tokens, expected * 7);
    assert_eq!(state.used_bytes, expected);
}

#[test]
fn concurrent_processes_never_exceed_hard_limit() {
    let dir = tempfile::tempdir().unwrap();
    let mut registry = Registry::open_in(dir.path()).unwrap();
    let inv = registry
        .create_investigation(NewInvestigation {
            project_root: "/p".into(),
            goal: None,
            soft_budget_tokens: 500,
            hard_budget_tokens: Some(500),
        })
        .unwrap();
    // 160 débits de 10 tokens tentés pour un plafond de 500 : exactement 50 passent.
    wait_all(spawn_workers(registry.path(), &inv.id, 10));
    let state = registry.budget(&inv.id).unwrap();
    assert_eq!(state.used_estimated_tokens, 500);
    assert_eq!(state.debits, 50);
}
