//! Clipboard source for the advertised ext/wlr data-control protocol.

use std::fs::File;
use std::io::{ErrorKind, Write};
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::Instant;

use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::{OFlags, fcntl_setfl};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_source_v1 as ext_source;
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_source_v1 as wlr_source;

use super::{
    Connection, DEADLINE, Device, Dispatch, QueueHandle, Reader, State, WaylandError, ext_manager,
    failed, wait, wlr_manager,
};
use crate::ClipboardError;
use crate::linux::ReplayOffer;
use crate::native::next_generation;

const MAX_SENDERS: usize = 8;

struct SourceData {
    offer: ReplayOffer,
    cancelled: AtomicBool,
    transfers: AtomicUsize,
}

struct SendLease(Arc<SourceData>);

impl Drop for SendLease {
    fn drop(&mut self) {
        self.0.transfers.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(in crate::linux) fn serve(offer: ReplayOffer, ready: SyncSender<Result<u32, ClipboardError>>) {
    let data = Arc::new(SourceData {
        offer,
        cancelled: AtomicBool::new(false),
        transfers: AtomicUsize::new(0),
    });
    match claim(&data) {
        Ok(mut reader) => {
            if ready.send(Ok(0)).is_ok() {
                dispatch(&mut reader, &data);
            }
        }
        Err(error) => {
            let _ = ready.send(Err(error));
        }
    }
    data.cancelled.store(true, Ordering::Release);
}

fn claim(data: &Arc<SourceData>) -> Result<Reader, ClipboardError> {
    let mut reader = Reader::open()?;
    let (_, manager_id) = reader
        .globals
        .ok_or_else(|| failed("find Wayland data control"))?;
    let registry = &reader._registry;
    let handle = reader.queue.handle();
    // Verify publication through an observed offer instead of treating a
    // compositor roundtrip as evidence that it accepted set_selection.
    let receipt = format!("application/x-ansa-replay-{:016x}", next_generation());
    match reader.device.as_ref() {
        Some(Device::Ext(device)) => {
            let manager = registry.bind::<ext_manager::ExtDataControlManagerV1, _, _>(
                manager_id,
                1,
                &handle,
                (),
            );
            let source = manager.create_data_source(&handle, Arc::clone(data));
            for (mime, _) in &data.offer.data {
                source.offer((*mime).to_owned());
            }
            source.offer(receipt.clone());
            device.set_selection(Some(&source));
            manager.destroy();
        }
        Some(Device::Wlr(device)) => {
            let manager = registry.bind::<wlr_manager::ZwlrDataControlManagerV1, _, _>(
                manager_id,
                1,
                &handle,
                (),
            );
            let source = manager.create_data_source(&handle, Arc::clone(data));
            for (mime, _) in &data.offer.data {
                source.offer((*mime).to_owned());
            }
            source.offer(receipt.clone());
            device.set_selection(Some(&source));
            manager.destroy();
        }
        None => return Err(failed("find Wayland data device")),
    }
    reader.sync(Instant::now() + DEADLINE)?;
    if data.cancelled.load(Ordering::Acquire) {
        return Err(ClipboardError::ClipboardChanged);
    }
    let receipt_observed = |observed: &Reader| {
        observed
            .state
            .selection
            .as_ref()
            .and_then(|selection| selection.types().ok())
            .is_some_and(|types| types.contains(&receipt))
    };
    if !receipt_observed(&reader) {
        // Some compositors do not send the source its own selection offer.
        if !receipt_observed(&Reader::open()?) {
            return Err(failed(
                "the compositor did not publish the clipboard selection",
            ));
        }
        reader.sync(Instant::now() + DEADLINE)?;
        if data.cancelled.load(Ordering::Acquire) {
            return Err(ClipboardError::ClipboardChanged);
        }
    }
    Ok(reader)
}

fn dispatch(reader: &mut Reader, data: &SourceData) {
    loop {
        if reader.queue.dispatch_pending(&mut reader.state).is_err()
            || reader.check_state().is_err()
            || reader.flush(Instant::now() + DEADLINE).is_err()
            || data.cancelled.load(Ordering::Acquire)
        {
            return;
        }
        let Some(guard) = reader.connection.prepare_read() else {
            continue;
        };
        if let Err(error) = poll(
            &mut [PollFd::new(&guard.connection_fd(), PollFlags::IN)],
            None,
        ) {
            if error == rustix::io::Errno::INTR {
                continue;
            }
            return;
        }
        match guard.read() {
            Ok(_) => {}
            Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
            Err(_) => return,
        }
    }
}

fn send(data: &Arc<SourceData>, mime: &str, fd: OwnedFd) {
    let Some(index) = data.offer.data.iter().position(|(name, _)| *name == mime) else {
        return;
    };
    if data.cancelled.load(Ordering::Acquire)
        || data
            .transfers
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |active| {
                (active < MAX_SENDERS).then_some(active + 1)
            })
            .is_err()
    {
        return;
    }
    let lease = SendLease(Arc::clone(data));
    let _ = std::thread::Builder::new()
        .name("ansa-clipboard-transfer".into())
        .spawn(move || {
            if fcntl_setfl(&fd, OFlags::NONBLOCK).is_err() {
                return;
            }
            let mut file = File::from(fd);
            let mut remaining = lease.0.offer.data[index].1.0.as_slice();
            let deadline = Instant::now() + DEADLINE;
            while !remaining.is_empty()
                && Instant::now() < deadline
                && !lease.0.cancelled.load(Ordering::Acquire)
            {
                match file.write(remaining) {
                    Ok(0) => break,
                    Ok(count) => remaining = &remaining[count..],
                    Err(error) if error.kind() == ErrorKind::Interrupted => {}
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        if wait(&file, PollFlags::OUT, deadline).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
}

macro_rules! selection_source {
    ($module:ident, $source:ident) => {
        impl Dispatch<$module::$source, Arc<SourceData>> for State {
            fn event(
                _: &mut Self,
                source: &$module::$source,
                event: $module::Event,
                data: &Arc<SourceData>,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    $module::Event::Send { mime_type, fd } => send(data, &mime_type, fd),
                    $module::Event::Cancelled => {
                        data.cancelled.store(true, Ordering::Release);
                        source.destroy();
                    }
                    _ => {}
                }
            }
        }
    };
}

selection_source!(ext_source, ExtDataControlSourceV1);
selection_source!(wlr_source, ZwlrDataControlSourceV1);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ClipboardContent;
    use crate::native::offer::{REPLAY_MARKER, URI_LIST};

    #[test]
    #[ignore = "sets CLIPBOARD; use a disposable single-seat Wayland compositor"]
    fn native_wayland_replay_round_trip() {
        fn receive(reader: &mut Reader, mime: &str, limit: usize) -> Vec<u8> {
            reader.probe().unwrap();
            let selection = reader.state.selection.clone().expect("published selection");
            let types = selection.types().unwrap();
            assert!(types.iter().any(|name| name == REPLAY_MARKER));
            assert!(types.iter().any(|name| name == mime));
            reader
                .receive(&selection, mime, Instant::now() + DEADLINE, limit)
                .unwrap()
                .0
                .clone()
        }
        let mut reader = Reader::open().expect("disposable one-seat compositor with data control");
        let text = "Wayland transfer fixture é\n".repeat(6_000);
        crate::linux::write(&ClipboardContent::text(text.clone())).unwrap();
        assert_eq!(
            receive(&mut reader, "text/plain;charset=utf-8", text.len()),
            text.as_bytes()
        );
        let paths = vec!["/tmp/é file".into(), "/tmp/a folder".into()];
        crate::linux::write(&ClipboardContent::file_list(paths)).unwrap();
        assert_eq!(
            receive(&mut reader, URI_LIST, 1024),
            b"file:///tmp/%C3%A9%20file\r\nfile:///tmp/a%20folder\r\n"
        );
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(3, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        crate::linux::write(&ClipboardContent::image(png.clone(), 3, 2)).unwrap();
        assert_eq!(receive(&mut reader, "image/png", 1024), png);
    }
}
