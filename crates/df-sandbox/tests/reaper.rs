//! The init's orphan reaper must never steal the exit status of a command the init runs itself.

use std::process::Command;

#[test]
fn commands_of_the_init_survive_the_orphan_reaper() {
    // As in the init: long-lived tracked children (the agents) keep the reaper waiting in
    // waitid, so it sees every exit at once; it runs for the life of the process.
    let mut agent = df_sandbox::exec::spawn_tracked(Command::new("sleep").arg("60")).unwrap();
    std::thread::spawn(|| df_sandbox::exec::reap_orphans_forever());
    let workers: Vec<_> = (0..4)
        .map(|_| {
            std::thread::spawn(|| {
                for _ in 0..150 {
                    let out = df_sandbox::exec::output_tracked(&mut Command::new("true"))
                        .expect("the reaper stole a tracked child");
                    assert!(out.status.success());
                }
            })
        })
        .collect();
    let results: Vec<_> = workers.into_iter().map(|w| w.join()).collect();
    let _ = agent.kill();
    let _ = agent.wait();
    assert!(
        results.iter().all(|r| r.is_ok()),
        "a command lost its exit status"
    );
}
