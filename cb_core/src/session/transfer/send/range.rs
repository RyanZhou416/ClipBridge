// cb_core/src/session/transfer/send/range.rs
//
// t52 阶段 3（纯移动，零语义变更）：单区间数据流发送与失败字节回滚。

use super::*;

/// 在一条数据流上发送**一个子区间**（B2）。
///
/// 头部写 `[u32 LE len][postcard(TransferHeader)]`，随后只写
/// `header.length` 个字节（不会读到文件 EOF 之后），最后 FIN。文件在区间起点
/// `seek`，因此多个区间任务可以并发读同一个文件、各自从自己的 offset 开始。
///
/// `bytes_sent` 是整个传输共享的原子计数：每写成功一块就累加，供控制器计算
/// 窗口 goodput；失败时把本次尝试已写的字节扣回，避免重试把 goodput 虚高。
pub(crate) async fn send_payload_range(
	conn: &Connection,
	path: &std::path::Path,
	header: TransferHeader,
	bytes_sent: &AtomicU64,
	budget: Arc<Semaphore>,
) -> std::result::Result<u64, RangeSendError> {
	// 会话级流数闸门：拿不到许可时等待，绝不无限开流。
	let _stream_permit = budget
		.acquire_owned()
		.await
		.map_err(|_| RangeSendError::Network {
			bytes: 0,
			message: "payload stream budget closed".to_string(),
		})?;

	let (mut send, _recv) = conn.open_bi().await.map_err(|e| RangeSendError::Network {
		bytes: 0,
		message: format!("open payload stream failed: {e}"),
	})?;
	write_payload_header(&mut send, &header)
		.await
		.map_err(|e| RangeSendError::Network {
			bytes: 0,
			message: e.to_string(),
		})?;

	let mut file = File::open(path).await.map_err(|e| RangeSendError::Local {
		bytes: 0,
		message: format!("payload file open failed: {e}"),
	})?;
	if header.offset > 0 {
		file.seek(SeekFrom::Start(header.offset))
			.await
			.map_err(|e| RangeSendError::Local {
				bytes: 0,
				message: format!("payload file seek failed: {e}"),
			})?;
	}
	let mut reader = BufReader::new(file);
	let mut buf = vec![0u8; UPLOAD_CHUNK_BYTES];
	let mut sent = 0u64;

	while sent < header.length {
		// 只读到本区间末尾：文件比声明长也不会把下一个区间的字节重复写入。
		let want = (header.length - sent).min(buf.len() as u64) as usize;
		let n = match reader.read(&mut buf[..want]).await {
			Ok(0) => {
				return Err(RangeSendError::Local {
					bytes: sent,
					message: format!(
						"payload file ended before range length: sent={sent}/{}",
						header.length
					),
				});
			}
			Ok(n) => n,
			Err(e) => {
				return Err(RangeSendError::Local {
					bytes: sent,
					message: format!("payload read failed: {e}"),
				});
			}
		};
		let timeout = chunk_send_timeout(n);
		match tokio::time::timeout(timeout, send.write_all(&buf[..n])).await {
			Ok(Ok(())) => {
				sent = sent.saturating_add(n as u64);
				bytes_sent.fetch_add(n as u64, Ordering::Relaxed);
			}
			Ok(Err(e)) => {
				rollback_sent_bytes(bytes_sent, sent);
				return Err(RangeSendError::Network {
					bytes: sent,
					message: format!("payload stream write failed: {e}"),
				});
			}
			Err(_) => {
				rollback_sent_bytes(bytes_sent, sent);
				return Err(RangeSendError::Network {
					bytes: sent,
					message: format!(
						"Send data chunk timeout (network congestion): chunk_bytes={n}, timeout_ms={}",
						timeout.as_millis()
					),
				});
			}
		}
	}

	// FIN：接收端把"读到 FIN"当作"本区间字节已全部到达"。
	if let Err(e) = send.finish() {
		rollback_sent_bytes(bytes_sent, sent);
		return Err(RangeSendError::Network {
			bytes: sent,
			message: format!("payload stream finish failed: {e}"),
		});
	}
	Ok(sent)
}

/// 区间发送失败时扣回本次尝试已写入的字节（供控制器 goodput 使用）。
pub(crate) fn rollback_sent_bytes(bytes_sent: &AtomicU64, sent: u64) {
	let _ = bytes_sent.try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
		Some(current.saturating_sub(sent))
	});
}
