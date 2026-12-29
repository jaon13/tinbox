//! Background TCP reader thread for fast-path VirtIO-vsock RX buffering.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use crate::vmm::openvmm_rpc::wait_tcp_readable;
use crate::vmm::vcpu_loop::VcpuWaker;

struct AsyncRxBuf {
    buf: VecDeque<u8>,
    eof: bool,
}

pub(super) struct AsyncTcpRx {
    shared: Arc<(Mutex<AsyncRxBuf>, Condvar)>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl AsyncTcpRx {
    pub(super) fn spawn(stream: TcpStream, cap: usize, waker: VcpuWaker) -> Self {
        let shared = Arc::new((
            Mutex::new(AsyncRxBuf {
                buf: VecDeque::new(),
                eof: false,
            }),
            Condvar::new(),
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let shared_c = Arc::clone(&shared);
        let stop_c = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            let mut scratch = vec![0u8; 65_536];
            let (lock, cvar) = &*shared_c;
            while !stop_c.load(Ordering::Relaxed) {
                let need_wait = match lock.lock() {
                    Ok(st) => {
                        if st.buf.len() >= cap {
                            let waited = cvar.wait_timeout(st, Duration::from_millis(50));
                            match waited {
                                Ok((g, _)) => g.buf.len() >= cap,
                                Err(_) => break,
                            }
                        } else {
                            false
                        }
                    }
                    Err(_) => break,
                };
                if need_wait {
                    continue;
                }
                match wait_tcp_readable(&stream, Duration::from_millis(50)) {
                    Ok(false) => continue,
                    Ok(true) => {}
                    Err(_) => {
                        if let Ok(mut st) = lock.lock() {
                            st.eof = true;
                        }
                        waker.wake();
                        break;
                    }
                }
                if stop_c.load(Ordering::Relaxed) {
                    break;
                }
                let mut pushed = false;
                let mut hit_eof = false;
                let mut avail = match lock.lock() {
                    Ok(st) => cap.saturating_sub(st.buf.len()),
                    Err(_) => break,
                };
                while avail > 0 && !stop_c.load(Ordering::Relaxed) {
                    let take = avail.min(scratch.len());
                    match (&stream).read(&mut scratch[..take]) {
                        Ok(0) => {
                            hit_eof = true;
                            break;
                        }
                        Ok(n) => {
                            if let Ok(mut st) = lock.lock() {
                                st.buf.extend(&scratch[..n]);
                                avail = cap.saturating_sub(st.buf.len());
                            } else {
                                hit_eof = true;
                                break;
                            }
                            pushed = true;
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(_) => {
                            hit_eof = true;
                            break;
                        }
                    }
                }
                if hit_eof {
                    if let Ok(mut st) = lock.lock() {
                        st.eof = true;
                    }
                    waker.wake();
                    break;
                }
                if pushed {
                    waker.wake();
                }
            }
        });

        Self {
            shared,
            stop,
            handle: Some(handle),
        }
    }

    pub(super) fn drain_into(&self, dst: &mut VecDeque<u8>, dst_cap: usize) -> (usize, bool) {
        let (lock, cvar) = &*self.shared;
        let Ok(mut st) = lock.lock() else {
            return (0, true);
        };
        let room = dst_cap.saturating_sub(dst.len());
        let mut moved = 0usize;
        if room > 0 && !st.buf.is_empty() {
            let take = room.min(st.buf.len());
            let (front, back) = st.buf.as_slices();
            let take_front = take.min(front.len());
            dst.extend(&front[..take_front]);
            let take_back = take - take_front;
            if take_back > 0 {
                dst.extend(&back[..take_back]);
            }
            st.buf.drain(..take);
            moved = take;
            cvar.notify_one();
        }
        let eof = st.eof && st.buf.is_empty();
        (moved, eof)
    }

    pub(super) fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let (_, cvar) = &*self.shared;
        cvar.notify_all();
        if let Some(h) = self.handle.take() {
            if h.join().is_err() {
                eprintln!("virtio-vsock async RX reader thread panicked");
            }
        }
    }
}

impl Drop for AsyncTcpRx {
    fn drop(&mut self) {
        self.stop();
    }
}
