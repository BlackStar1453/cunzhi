//! 提问窗口与提问方经真实 Unix socket 的往返。
use super::client::{ask, ask_or_spawn, bind_host, until_cancelled};
use super::host::{QueueChange, QueueHost};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn req(id: &str) -> serde_json::Value {
    serde_json::json!({ "id": id, "message": format!("问题 {id}") })
}

struct Fixture {
    _dir: tempfile::TempDir,
    path: PathBuf,
    host: QueueHost,
    changes: Arc<Mutex<Vec<QueueChange>>>,
}

async fn start_host() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("q.sock");
    let changes: Arc<Mutex<Vec<QueueChange>>> = Arc::default();
    let sink = changes.clone();
    let host = QueueHost::new(move |c| sink.lock().unwrap().push(c));
    let listener = bind_host(&path).await.unwrap().expect("应当成为托管方");
    let serving = host.clone();
    tokio::spawn(async move { serving.serve(listener).await });
    Fixture { _dir: dir, path, host, changes }
}

async fn wait_until(mut ok: impl FnMut() -> bool) {
    for _ in 0..200 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("等待超时");
}

fn ids(host: &QueueHost) -> Vec<String> {
    host.snapshot().into_iter().map(|c| c.id).collect()
}

fn spawn_ask(path: &Path, id: &str) -> tokio::task::JoinHandle<std::io::Result<Option<String>>> {
    let path = path.to_path_buf();
    let request = req(id);
    tokio::spawn(async move { ask(&path, &request).await })
}

#[tokio::test]
async fn answer_goes_back_to_the_asker() {
    let f = start_host().await;
    let asking = spawn_ask(&f.path, "a");
    wait_until(|| ids(&f.host) == ["a"]).await;
    assert_eq!(f.host.snapshot()[0].request["message"], "问题 a");

    assert!(f.host.answer("a", "\"好\"".into()));
    assert_eq!(asking.await.unwrap().unwrap(), Some("\"好\"".to_string()));
    assert!(f.host.snapshot().is_empty());
}

#[tokio::test]
async fn several_askers_share_one_queue_and_get_their_own_answers() {
    let f = start_host().await;
    let a = spawn_ask(&f.path, "a");
    wait_until(|| ids(&f.host) == ["a"]).await;
    let b = spawn_ask(&f.path, "b");
    wait_until(|| ids(&f.host) == ["a", "b"]).await;

    assert!(f.host.answer("b", "\"给 b\"".into()));
    assert!(f.host.answer("a", "\"给 a\"".into()));
    assert_eq!(a.await.unwrap().unwrap(), Some("\"给 a\"".to_string()));
    assert_eq!(b.await.unwrap().unwrap(), Some("\"给 b\"".to_string()));
}

#[tokio::test]
async fn head_change_is_reported_only_when_head_changes() {
    let f = start_host().await;
    let _a = spawn_ask(&f.path, "a");
    wait_until(|| ids(&f.host) == ["a"]).await;
    let _b = spawn_ask(&f.path, "b");
    wait_until(|| ids(&f.host) == ["a", "b"]).await;
    f.host.answer("a", "\"x\"".into());

    let flags: Vec<bool> = f.changes.lock().unwrap().iter().map(|c| c.head_changed).collect();
    // a 到达成为队首 / b 排在后面不换队首 / 答完 a 换成 b
    assert_eq!(flags, [true, false, true]);
}

#[tokio::test]
async fn asker_that_goes_away_has_its_card_removed() {
    let f = start_host().await;
    let _a = spawn_ask(&f.path, "a");
    let b = spawn_ask(&f.path, "b");
    wait_until(|| f.host.snapshot().len() == 2).await;
    b.abort();
    wait_until(|| f.host.snapshot().len() == 1).await;
    assert_eq!(ids(&f.host), ["a"]);
    assert!(!f.host.answer("b", "\"迟到\"".into()));
}

fn parked(host: &QueueHost) -> Vec<String> {
    host.parked_snapshot().into_iter().map(|c| c.id).collect()
}

#[tokio::test]
async fn parking_the_only_card_empties_queue_and_resume_brings_it_back() {
    let f = start_host().await;
    let a = spawn_ask(&f.path, "a");
    wait_until(|| ids(&f.host) == ["a"]).await;
    assert!(f.host.park("a"));
    assert!(ids(&f.host).is_empty());
    assert_eq!(parked(&f.host), ["a"]);
    {
        let changes = f.changes.lock().unwrap();
        let last = changes.last().unwrap();
        assert!(last.head_changed && last.cards.is_empty());
        assert_eq!(last.parked.len(), 1);
    }
    assert!(f.host.resume("a"));
    assert_eq!(ids(&f.host), ["a"]);
    assert!(f.changes.lock().unwrap().last().unwrap().head_changed);
    // 提问方一直在等，放回后还能正常回答
    assert!(f.host.answer("a", "\"好\"".into()));
    assert_eq!(a.await.unwrap().unwrap().as_deref(), Some("\"好\""));
}

#[tokio::test]
async fn disconnect_removes_parked_card() {
    let f = start_host().await;
    let a = spawn_ask(&f.path, "a");
    wait_until(|| ids(&f.host) == ["a"]).await;
    f.host.park("a");
    a.abort();
    wait_until(|| parked(&f.host).is_empty()).await;
    assert!(!f.host.resume("a"));
}

#[tokio::test]
async fn closing_the_window_releases_parked_askers() {
    let f = start_host().await;
    let a = spawn_ask(&f.path, "a");
    wait_until(|| ids(&f.host) == ["a"]).await;
    f.host.park("a");
    f.host.close_all();
    assert_eq!(a.await.unwrap().unwrap(), None);
    assert!(parked(&f.host).is_empty());
}

#[tokio::test]
async fn closing_the_window_releases_waiting_askers() {
    let f = start_host().await;
    let a = spawn_ask(&f.path, "a");
    wait_until(|| ids(&f.host) == ["a"]).await;
    f.host.close_all();
    assert_eq!(a.await.unwrap().unwrap(), None);
}

#[tokio::test]
async fn second_host_backs_off_while_first_is_alive() {
    let f = start_host().await;
    assert!(bind_host(&f.path).await.unwrap().is_none());
}

#[tokio::test]
async fn stale_socket_file_is_taken_over() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("q.sock");
    let first = bind_host(&path).await.unwrap().unwrap();
    drop(first); // 进程崩溃后文件还在
    assert!(path.exists());
    assert!(bind_host(&path).await.unwrap().is_some());
}

#[tokio::test]
async fn asking_with_no_window_spawns_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("q.sock");
    let spawned: Arc<Mutex<Option<QueueHost>>> = Arc::default();
    let slot = spawned.clone();
    let spawn_path = path.clone();
    let spawn = move || {
        // 模拟拉起提问窗口进程：稍后才开始监听
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let host = QueueHost::new(|_| {});
            let listener = bind_host(&spawn_path).await.unwrap().unwrap();
            *slot.lock().unwrap() = Some(host.clone());
            host.serve(listener).await;
        });
        Ok(())
    };
    let request = req("a");
    let asking_path = path.clone();
    let asking = tokio::spawn(async move {
        ask_or_spawn(&asking_path, &request, spawn, Duration::from_secs(3)).await
    });
    wait_until(|| spawned.lock().unwrap().as_ref().map_or(false, |h| h.snapshot().len() == 1)).await;
    let host = spawned.lock().unwrap().clone().unwrap();
    host.answer("a", "\"ok\"".into());
    assert_eq!(asking.await.unwrap().unwrap(), Some("\"ok\"".to_string()));
}

#[tokio::test]
async fn asking_fails_when_window_never_comes_up() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("q.sock");
    let result = ask_or_spawn(&path, &req("a"), || Ok(()), Duration::from_millis(300)).await;
    assert!(result.is_err());
}

#[test]
fn only_one_of_many_simultaneous_hosts_wins() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("q.sock");
    let barrier = Arc::new(std::sync::Barrier::new(20));
    let handles: Vec<_> = (0..20)
        .map(|_| {
            let path = path.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                rt.block_on(async {
                    barrier.wait();
                    let bound = bind_host(&path).await.unwrap();
                    // 持有到所有人都比完，模拟托管方一直活着
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    bound.is_some()
                })
            })
        })
        .collect();
    let winners = handles.into_iter().map(|h| h.join().unwrap()).filter(|w| *w).count();
    assert_eq!(winners, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn last_notification_always_matches_final_queue() {
    for round in 0..20 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.sock");
        let last: Arc<Mutex<Option<Vec<String>>>> = Arc::default();
        let sink = last.clone();
        let counter = Arc::new(std::sync::atomic::AtomicUsize::new(round));
        let host = QueueHost::new(move |c: QueueChange| {
            // 通知回调快慢不一，放大乱序
            let n = counter.fetch_add(7, std::sync::atomic::Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis((n % 5) as u64));
            *sink.lock().unwrap() = Some(c.cards.into_iter().map(|c| c.id).collect());
        });
        let binding = bind_host(&path).await.unwrap().unwrap();
        let serving = host.clone();
        tokio::spawn(async move { serving.serve(binding).await });

        let askers: Vec<_> = (0..6).map(|i| spawn_ask(&path, &format!("q{i}"))).collect();
        wait_until(|| host.snapshot().len() == 6).await;
        let answering: Vec<_> = (0..4)
            .map(|i| {
                let host = host.clone();
                tokio::task::spawn_blocking(move || host.answer(&format!("q{i}"), "\"ok\"".into()))
            })
            .collect();
        askers[5].abort();
        for a in answering {
            a.await.unwrap();
        }
        wait_until(|| host.snapshot().len() == 1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(last.lock().unwrap().clone().unwrap(), ids(&host), "第 {round} 轮");
    }
}

/// agent 那边放弃了这次提问（Claude Code 被打断或空闲超时后发来取消通知）：
/// 卡片必须立刻撤走，不能留在窗口里让人答一张没人接的卡。
#[tokio::test]
async fn cancelling_the_asker_withdraws_its_card() {
    let f = start_host().await;
    let ct = tokio_util::sync::CancellationToken::new();
    let (path, request, token) = (f.path.clone(), req("a"), ct.clone());
    let asking = tokio::spawn(async move { until_cancelled(&token, ask(&path, &request)).await });
    wait_until(|| ids(&f.host) == ["a"]).await;
    ct.cancel();
    wait_until(|| ids(&f.host).is_empty()).await;
    assert!(asking.await.unwrap().is_none());
    assert!(!f.host.answer("a", "\"迟到\"".into()));
}

// ---- 无人值守（ADR-0006）----

use crate::auto_reply::{AutoReplyConfig, Mode};

const MIN: i64 = 60_000;

fn cfg(mode: Mode, minutes: u32) -> AutoReplyConfig {
    AutoReplyConfig { mode, timeout_minutes: minutes }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn req_with(id: &str, options: &[&str]) -> serde_json::Value {
    serde_json::json!({ "id": id, "message": format!("问题 {id}"), "predefined_options": options })
}

fn spawn_ask_req(path: &Path, request: serde_json::Value) -> tokio::task::JoinHandle<std::io::Result<Option<String>>> {
    let path = path.to_path_buf();
    tokio::spawn(async move { ask(&path, &request).await })
}

fn reply(answer: std::io::Result<Option<String>>) -> serde_json::Value {
    serde_json::from_str(&answer.unwrap().expect("应当收到回答")).unwrap()
}

#[tokio::test]
async fn timeout_mode_answers_with_recommended_option_after_n_minutes() {
    let f = start_host().await;
    let asking = spawn_ask_req(&f.path, req_with("a", &["好（推荐）", "不好"]));
    wait_until(|| ids(&f.host) == ["a"]).await;

    let c = cfg(Mode::Timeout, 60);
    assert_eq!(f.host.auto_answer_due(now() + 59 * MIN, &c), 0, "没到时间不回复");
    assert_eq!(f.host.auto_answer_due(now() + 61 * MIN, &c), 1);
    let v = reply(asking.await.unwrap());
    assert_eq!(v["selected_options"], serde_json::json!(["好（推荐）"]));
    assert_eq!(v["metadata"]["source"], "auto_reply");
    assert!(f.host.snapshot().is_empty());
}

#[tokio::test]
async fn wait_mode_never_auto_answers() {
    let f = start_host().await;
    let _asking = spawn_ask_req(&f.path, req_with("a", &["好（推荐）"]));
    wait_until(|| ids(&f.host) == ["a"]).await;
    assert_eq!(f.host.auto_answer_due(now() + 10_000 * MIN, &cfg(Mode::Wait, 1)), 0);
    assert_eq!(ids(&f.host), ["a"]);
}

#[tokio::test]
async fn parked_cards_are_not_auto_answered_and_resume_restarts_the_clock() {
    let f = start_host().await;
    let asking = spawn_ask_req(&f.path, req_with("a", &["好（推荐）"]));
    wait_until(|| ids(&f.host) == ["a"]).await;
    let c = cfg(Mode::Timeout, 60);

    f.host.park("a");
    assert_eq!(f.host.auto_answer_due(now() + 120 * MIN, &c), 0, "待会处理的卡片不计时");
    assert_eq!(f.host.auto_answer_due(now() + 120 * MIN, &cfg(Mode::Full, 1)), 0, "全权也不动待会处理的卡片");

    f.host.resume("a");
    assert_eq!(f.host.auto_answer_due(now() + 30 * MIN, &c), 0, "放回队首后重新计时");
    assert_eq!(f.host.auto_answer_due(now() + 61 * MIN, &c), 1);
    reply(asking.await.unwrap());
}

#[tokio::test]
async fn unsent_input_blocks_auto_answer_and_clearing_it_restarts_the_clock() {
    let f = start_host().await;
    let asking = spawn_ask_req(&f.path, req_with("a", &["好（推荐）"]));
    wait_until(|| ids(&f.host) == ["a"]).await;
    let c = cfg(Mode::Timeout, 60);

    f.host.set_draft("a", true);
    assert_eq!(f.host.auto_answer_due(now() + 120 * MIN, &c), 0, "有没发出的内容不回复");
    assert_eq!(f.host.auto_answer_due(now() + 120 * MIN, &cfg(Mode::Full, 1)), 0);

    f.host.set_draft("a", false);
    assert_eq!(f.host.auto_answer_due(now() + 30 * MIN, &c), 0, "清空后重新计时");
    assert_eq!(f.host.auto_answer_due(now() + 61 * MIN, &c), 1);
    reply(asking.await.unwrap());
}

#[tokio::test]
async fn reset_clocks_restarts_waiting_for_cards_already_in_queue() {
    let f = start_host().await;
    let asking = spawn_ask_req(&f.path, req_with("a", &["好（推荐）"]));
    wait_until(|| ids(&f.host) == ["a"]).await;
    let c = cfg(Mode::Timeout, 60);

    f.host.mode_changed(now() + 100 * MIN);
    assert_eq!(f.host.auto_answer_due(now() + 120 * MIN, &c), 0);
    assert_eq!(f.host.auto_answer_due(now() + 161 * MIN, &c), 1);
    reply(asking.await.unwrap());
}

#[tokio::test]
async fn switching_to_full_answers_every_queued_card_at_once() {
    let f = start_host().await;
    let a = spawn_ask_req(&f.path, req_with("a", &["好（推荐）"]));
    wait_until(|| ids(&f.host) == ["a"]).await;
    let b = spawn_ask_req(&f.path, req_with("b", &["执行", "取消"]));
    wait_until(|| ids(&f.host) == ["a", "b"]).await;

    assert_eq!(f.host.auto_answer_due(now(), &cfg(Mode::Full, 60)), 2);
    assert_eq!(reply(a.await.unwrap())["selected_options"], serde_json::json!(["好（推荐）"]));
    assert_eq!(reply(b.await.unwrap())["selected_options"], serde_json::json!(["取消"]));
}

#[tokio::test]
async fn full_mode_answers_new_questions_without_queueing_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("q.sock");
    let changes: Arc<Mutex<Vec<QueueChange>>> = Arc::default();
    let sink = changes.clone();
    let logged: Arc<Mutex<Vec<String>>> = Arc::default();
    let log_sink = logged.clone();
    let host = QueueHost::new(move |c| sink.lock().unwrap().push(c))
        .with_auto_reply(|| cfg(Mode::Full, 60), move |card, _| log_sink.lock().unwrap().push(card.id.clone()));
    let listener = bind_host(&path).await.unwrap().unwrap();
    let serving = host.clone();
    tokio::spawn(async move { serving.serve(listener).await });

    let v = reply(spawn_ask_req(&path, req_with("a", &["好（推荐）"])).await.unwrap());
    assert_eq!(v["metadata"]["source"], "auto_reply");
    assert_eq!(*logged.lock().unwrap(), ["a"]);
    assert!(changes.lock().unwrap().iter().all(|c| c.cards.is_empty()), "卡片不进队列、窗口不弹");
}

#[tokio::test]
async fn timeout_answers_are_reported_to_the_logger() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("q.sock");
    let logged: Arc<Mutex<Vec<String>>> = Arc::default();
    let log_sink = logged.clone();
    let host = QueueHost::new(|_| {}).with_auto_reply(AutoReplyConfig::default, move |card, answer| {
        log_sink.lock().unwrap().push(format!("{}:{:?}", card.id, answer.selected))
    });
    let listener = bind_host(&path).await.unwrap().unwrap();
    let serving = host.clone();
    tokio::spawn(async move { serving.serve(listener).await });
    let asking = spawn_ask_req(&path, req_with("a", &["好（推荐）"]));
    wait_until(|| host.snapshot().len() == 1).await;
    assert_eq!(host.auto_answer_due(now() + 61 * MIN, &cfg(Mode::Timeout, 60)), 1);
    reply(asking.await.unwrap());
    assert_eq!(*logged.lock().unwrap(), ["a:Some(\"好（推荐）\")"]);
}

#[tokio::test]
async fn draft_left_on_a_parked_card_does_not_block_it_forever() {
    let f = start_host().await;
    let asking = spawn_ask_req(&f.path, req_with("a", &["好（推荐）"]));
    wait_until(|| ids(&f.host) == ["a"]).await;
    let c = cfg(Mode::Timeout, 60);

    f.host.set_draft("a", true); // 打了字，没发
    f.host.park("a"); // 卡片卸载，前端不会再报「清空」
    f.host.resume("a");
    assert_eq!(f.host.auto_answer_due(now() + 61 * MIN, &c), 1);
    reply(asking.await.unwrap());
}

#[tokio::test]
async fn draft_only_counts_while_the_card_is_head() {
    let f = start_host().await;
    let a = spawn_ask_req(&f.path, req_with("a", &["好（推荐）"]));
    wait_until(|| ids(&f.host) == ["a"]).await;
    let b = spawn_ask_req(&f.path, req_with("b", &["好（推荐）"]));
    wait_until(|| ids(&f.host) == ["a", "b"]).await;
    f.host.set_draft("a", true);
    f.host.park("b");
    f.host.resume("b"); // b 回到队首，a 的输入框已卸载
    assert_eq!(f.host.auto_answer_due(now() + 61 * MIN, &cfg(Mode::Timeout, 60)), 2);
    reply(a.await.unwrap());
    reply(b.await.unwrap());
}

#[tokio::test]
async fn starting_to_type_also_restarts_the_clock() {
    let f = start_host().await;
    let asking = spawn_ask_req(&f.path, req_with("a", &["好（推荐）"]));
    wait_until(|| ids(&f.host) == ["a"]).await;
    let b = spawn_ask_req(&f.path, req_with("p", &["好（推荐）"]));
    wait_until(|| ids(&f.host) == ["a", "p"]).await;
    f.host.park("p");
    let c = cfg(Mode::Timeout, 60);
    // 第 0 分钟入队；第 50 分钟开始打字 → 起点移到第 50 分钟
    f.host.set_draft_at("a", true, now() + 50 * MIN);
    f.host.resume("p"); // p 回到队首，a 被挤下（输入标记不再算数）
    assert_eq!(f.host.auto_answer_due(now() + 61 * MIN, &c), 1, "只有 p 到期；a 从打字起才 11 分钟");
    reply(b.await.unwrap());
    // a 回到队首、输入标记还在：不代答；前端重建输入框（空的）会报「清空」，从那时重新计时
    assert_eq!(f.host.auto_answer_due(now() + 111 * MIN, &c), 0);
    f.host.set_draft_at("a", false, now() + 70 * MIN);
    assert_eq!(f.host.auto_answer_due(now() + 129 * MIN, &c), 0);
    assert_eq!(f.host.auto_answer_due(now() + 131 * MIN, &c), 1);
    reply(asking.await.unwrap());
}

#[tokio::test]
async fn full_mode_leaves_a_card_the_user_brought_back() {
    let f = start_host().await;
    let asking = spawn_ask_req(&f.path, req_with("a", &["好（推荐）"]));
    wait_until(|| ids(&f.host) == ["a"]).await;
    f.host.park("a");
    f.host.resume("a"); // 用户特意点回来，想自己答
    assert_eq!(f.host.auto_answer_due(now(), &cfg(Mode::Full, 60)), 0);
    // 超时模式照常计时
    assert_eq!(f.host.auto_answer_due(now() + 61 * MIN, &cfg(Mode::Timeout, 60)), 1);
    reply(asking.await.unwrap());
}

#[tokio::test]
async fn switching_to_full_later_still_answers_a_card_brought_back_earlier() {
    let f = start_host().await;
    let asking = spawn_ask_req(&f.path, req_with("a", &["好（推荐）"]));
    wait_until(|| ids(&f.host) == ["a"]).await;
    f.host.park("a");
    f.host.resume("a"); // 一直等模式下点回来，之后人走了
    f.host.mode_changed(now()); // 切到全权
    assert_eq!(f.host.auto_answer_due(now(), &cfg(Mode::Full, 60)), 1);
    reply(asking.await.unwrap());
}

// ---- 卡片离开的原因（ADR-0007 第 3 步：其它端标「已在 X 端回答」）----
use super::host::Resolution;

fn resolved(f: &Fixture) -> Vec<(String, Resolution)> {
    f.changes.lock().unwrap().iter().flat_map(|c| c.resolved.clone()).collect()
}

#[tokio::test]
async fn answered_card_reports_its_source() {
    let f = start_host().await;
    let asking = spawn_ask(&f.path, "a");
    wait_until(|| ids(&f.host) == ["a"]).await;
    let response = serde_json::json!({ "user_input": "好", "metadata": { "source": "feishu" } });
    assert!(f.host.answer("a", response.to_string()));
    asking.await.unwrap().unwrap();
    assert_eq!(resolved(&f), vec![("a".to_string(), Resolution::Answered { source: "feishu".into() })]);
}

#[tokio::test]
async fn answer_without_metadata_has_empty_source() {
    let f = start_host().await;
    let asking = spawn_ask(&f.path, "a");
    wait_until(|| ids(&f.host) == ["a"]).await;
    assert!(f.host.answer("a", "\"好\"".into()));
    asking.await.unwrap().unwrap();
    assert_eq!(resolved(&f), vec![("a".to_string(), Resolution::Answered { source: String::new() })]);
}

#[tokio::test]
async fn disconnected_asker_reports_withdrawn_once() {
    let f = start_host().await;
    let asking = spawn_ask(&f.path, "a");
    wait_until(|| ids(&f.host) == ["a"]).await;
    asking.abort();
    wait_until(|| f.host.snapshot().is_empty()).await;
    wait_until(|| !resolved(&f).is_empty()).await;
    assert_eq!(resolved(&f), vec![("a".to_string(), Resolution::Withdrawn)]);
}

#[tokio::test]
async fn parking_is_not_a_resolution() {
    let f = start_host().await;
    let _asking = spawn_ask(&f.path, "a");
    wait_until(|| ids(&f.host) == ["a"]).await;
    assert!(f.host.park("a"));
    assert!(resolved(&f).is_empty());
}

#[tokio::test]
async fn renotify_sends_latest_queue_without_changing_head() {
    let f = start_host().await;
    let _asking = spawn_ask(&f.path, "a");
    wait_until(|| ids(&f.host) == ["a"]).await;
    let before = f.changes.lock().unwrap().len();
    f.host.renotify();
    let changes = f.changes.lock().unwrap();
    assert_eq!(changes.len(), before + 1);
    let last = changes.last().unwrap();
    assert_eq!(last.cards.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["a"]);
    assert!(!last.head_changed);
}
