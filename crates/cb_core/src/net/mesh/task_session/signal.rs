//! Host lifecycle signal supervision (`HostSignal`, §4.4.8): network change
//! debounced redial, system sleep/wake task suspend/resume and foreground wake.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use super::driver::on_peer_trusted;
use super::{cancel_all_incoming_tasks, emit_task_updated, is_sleeping};
use crate::api::events::LogLevel;
use crate::api::transfers::types::HostSignal;
use crate::domain::peers::tx_list_trusted_peers_for_reconnect;
use crate::domain::transfers::{tx_apply_system_sleep, tx_apply_system_wake};
use crate::net::mesh::runtime::spawn_control_dial;
use crate::net::mesh::session::CtrlSession;
use crate::net::mesh::state::{endpoint_addr_from_parts, MeshShared};
use crate::runtime::tasks;
use crate::util::time::now_ms;

pub(crate) fn on_host_signal(shared: &Arc<MeshShared>, signal: HostSignal) {
	if shared.is_shutdown() {
		return;
	}
	match signal {
		HostSignal::NetworkChanged => {
			shared.dial_state.lock().clear();
			let seq = shared
				.net_signal_seq
				.fetch_add(1, Ordering::AcqRel)
				.wrapping_add(1);
			let shared_c = Arc::clone(shared);
			drop(shared.tasks.spawn(async move {
				tokio::select! {
					_ = tokio::time::sleep(Duration::from_millis(250)) => {}
					_ = shared_c.cancel.cancelled() => return,
				}
				if shared_c.is_shutdown()
					|| is_sleeping(&shared_c)
					|| shared_c.net_signal_seq.load(Ordering::Acquire) != seq
				{
					return;
				}
				redial_offline_trusted_peers(&shared_c).await;
			}));
		}
		HostSignal::SystemSleep => {
			shared.sleeping.store(true, Ordering::Release);
			cancel_all_incoming_tasks(shared);
			let shared_c = Arc::clone(shared);
			drop(shared.tasks.spawn(async move {
				if !is_sleeping(&shared_c) || shared_c.is_shutdown() {
					return;
				}
				let db = Arc::clone(&shared_c);
				if let Ok(paused) = tasks::run_blocking(move || {
					db.state_db
						.run_write_tx(|tx| tx_apply_system_sleep(tx, now_ms()))
				})
				.await
				{
					for task in paused {
						emit_task_updated(&shared_c, &task);
					}
				}
			}));
		}
		HostSignal::SystemWake => {
			shared.sleeping.store(false, Ordering::Release);
			shared.dial_state.lock().clear();
			let shared_c = Arc::clone(shared);
			drop(shared.tasks.spawn(async move {
				resume_after_wake(&shared_c).await;
			}));
		}
		HostSignal::AppForeground => {
			shared.foreground.store(true, Ordering::Release);
			if !is_sleeping(shared) {
				shared.dial_state.lock().clear();
				let shared_c = Arc::clone(shared);
				drop(shared.tasks.spawn(async move {
					resume_after_wake(&shared_c).await;
				}));
			}
		}
		HostSignal::AppBackground => {
			shared.foreground.store(false, Ordering::Release);
			shared.log(LogLevel::Debug, "host signal: app_background");
		}
		HostSignal::WindowVisibility => {
			shared.log(LogLevel::Debug, "host signal: window_visibility");
		}
	}
}

async fn resume_after_wake(shared: &Arc<MeshShared>) {
	if shared.is_shutdown() || is_sleeping(shared) {
		return;
	}
	let shared_c = Arc::clone(shared);
	if let Ok(resumed) = tasks::run_blocking(move || {
		shared_c
			.state_db
			.run_write_tx(|tx| tx_apply_system_wake(tx, now_ms()))
	})
	.await
	{
		for task in resumed {
			emit_task_updated(shared, &task);
		}
	}
	let sessions: Vec<Arc<CtrlSession>> = shared.sessions.lock().values().cloned().collect();
	for session in sessions {
		on_peer_trusted(shared, &session).await;
	}
	redial_offline_trusted_peers(shared).await;
}

async fn redial_offline_trusted_peers(shared: &Arc<MeshShared>) {
	if shared.is_shutdown() || is_sleeping(shared) {
		return;
	}
	let shared_c = Arc::clone(shared);
	let Ok(peers) = tasks::run_blocking(move || {
		shared_c
			.state_db
			.run_read_tx(tx_list_trusted_peers_for_reconnect)
	})
	.await
	else {
		return;
	};
	let policy = shared.network_policy.read().clone();
	for row in peers {
		let eid = row.endpoint_id;
		let online = shared
			.sessions
			.lock()
			.get(&eid)
			.is_some_and(|s| s.is_trusted());
		if online || shared.dialing.lock().contains(&eid) {
			continue;
		}
		let (direct, relays) = match &row.last_addrs {
			Some(addrs) => (
				addrs.direct_addrs.clone(),
				addrs.relay_url.clone().into_iter().collect::<Vec<_>>(),
			),
			None => (Vec::new(), Vec::new()),
		};
		if let Some(target) = endpoint_addr_from_parts(&policy, &eid, &direct, &relays) {
			let _ = spawn_control_dial(shared, &eid, target, None, None, true);
		}
	}
}
