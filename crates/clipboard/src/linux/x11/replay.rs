//! Owns CLIPBOARD on a dedicated connection until replaced.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::mpsc::SyncSender;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, poll};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::res::{Client, ConnectionExt as _};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, PropMode, Property,
    SelectionNotifyEvent, SelectionRequestEvent, Window,
};
use x11rb::wrapper::ConnectionExt as _;

use super::{MAX_EVENTS, Reader, SelectionServer, XServer, atom, failed, make_window, wait};
use crate::ClipboardError;
use crate::linux::{PasteTarget, ReplayOffer};
use crate::native::offer::{MAX_BYTES, MAX_OFFER_TYPES, REPLAY_MARKER, Scratch};

const MAX_TRANSFERS: usize = 8;
const TRANSFER_LIMIT: Duration = Duration::from_secs(3);
const PASTE_LIMIT: Duration = Duration::from_secs(4);
const DELIVERY_QUIET: Duration = Duration::from_millis(180);

type Representations = Vec<(Atom, Scratch)>;

struct Restore {
    previous: Representations,
    client: Client,
    target: PasteTarget,
    generation: u64,
    expires: Instant,
    delivered: Option<Instant>,
}

impl Restore {
    fn received(&mut self, window: Window) {
        if self.target.dispatched.load(Ordering::Acquire)
            && window & !self.client.resource_mask == self.client.resource_base
        {
            self.delivered = Some(Instant::now() + DELIVERY_QUIET);
        }
    }
}

fn destination_client(reader: &Reader, target: Window) -> Option<Client> {
    reader
        .conn
        .res_query_clients()
        .ok()?
        .reply()
        .ok()?
        .clients
        .into_iter()
        .find(|client| target & !client.resource_mask == client.resource_base)
}

fn snapshot(reader: &mut Reader, generation: u64) -> Result<Representations, ClipboardError> {
    if reader.owner == x11rb::NONE {
        return Ok(Vec::new());
    }
    let window = make_window(&reader.conn, reader.root)?;
    let result = (|| {
        let raw = reader.transfer(
            window,
            generation,
            reader.targets,
            AtomEnum::ATOM.into(),
            32,
            MAX_OFFER_TYPES * 4,
        )?;
        let (targets, remainder) = raw.0.as_chunks::<4>();
        if !remainder.is_empty() {
            return Err(failed("read previous X11 clipboard targets"));
        }
        let mut data: Representations = Vec::new();
        let mut remaining = MAX_BYTES;
        for bytes in targets {
            let target = Atom::from_ne_bytes(*bytes);
            let name = reader
                .conn
                .get_atom_name(target)
                .map_err(|_| failed("look up previous clipboard target"))?
                .reply()
                .map_err(|_| failed("look up previous clipboard target"))?
                .name;
            match name.as_slice() {
                b"TARGETS" | b"TIMESTAMP" | b"MULTIPLE" | b"SAVE_TARGETS" => continue,
                b"UTF8_STRING"
                | b"STRING"
                | b"COMPOUND_TEXT"
                | b"text/plain"
                | b"text/plain;charset=utf-8"
                | b"text/html"
                | b"text/rtf"
                | b"application/rtf"
                | b"text/uri-list"
                | b"x-special/gnome-copied-files"
                | b"application/x-kde-cutselection"
                | b"image/png"
                | b"image/jpeg"
                | b"image/tiff"
                | b"image/bmp" => {}
                marker if marker == REPLAY_MARKER.as_bytes() => {}
                // Unknown targets may be imperative conversions such as DELETE.
                // Do not request them or claim to have a complete snapshot.
                _ => return Err(failed("preserve all previous clipboard formats")),
            }
            if data.iter().any(|(atom, _)| *atom == target) {
                continue;
            }
            let bytes = reader.transfer(window, generation, target, target, 8, remaining)?;
            remaining -= bytes.0.len();
            data.push((target, bytes));
        }
        if data.is_empty() {
            return Err(failed("preserve previous clipboard contents"));
        }
        Ok(data)
    })();
    let _ = reader.conn.destroy_window(window);
    let _ = reader.conn.flush();
    result
}

fn sync_owner(reader: &mut Reader, pending: &mut VecDeque<Event>) -> Result<(), ClipboardError> {
    let owner = XServer(&reader.conn).selection_owner(reader.clipboard)?;
    for _ in 0..MAX_EVENTS {
        match reader.poll_event()? {
            Some(
                event @ (Event::SelectionRequest(_)
                | Event::SelectionClear(_)
                | Event::PropertyNotify(_)
                | Event::DestroyNotify(_)),
            ) => pending.push_back(event),
            Some(_) => {}
            None => {
                if owner != reader.owner {
                    reader.set_owner(owner);
                }
                return Ok(());
            }
        }
    }
    Err(failed("synchronize X11 clipboard owner"))
}

fn change_owner(
    reader: &mut Reader,
    owner: Window,
    expected: Option<u64>,
    pending: &mut VecDeque<Event>,
) -> Result<(), ClipboardError> {
    XServer(&reader.conn).grab()?;
    let result = (|| {
        sync_owner(reader, pending)?;
        if expected.is_some_and(|generation| generation != reader.generation)
            || pending.iter().any(|event| matches!(event, Event::SelectionRequest(request) if request.owner == reader.owner))
        {
            return Err(ClipboardError::ClipboardChanged);
        }
        reader
            .conn
            .set_selection_owner(owner, reader.clipboard, x11rb::CURRENT_TIME)
            .map_err(|_| failed("set X11 clipboard owner"))?
            .check()
            .map_err(|_| failed("set X11 clipboard owner"))?;
        sync_owner(reader, pending)?;
        if reader.owner != owner {
            return Err(failed("verify X11 clipboard owner"));
        }
        Ok(())
    })();
    let release = XServer(&reader.conn).ungrab();
    result.and(release)
}

struct Transfer {
    requestor: Window,
    property: Atom,
    target: Atom,
    representation: usize,
    offset: usize,
    deadline: Instant,
}

struct Owner {
    reader: Reader,
    selection_window: Window,
    data: Representations,
    restore: Option<Restore>,
    pending: VecDeque<Event>,
    transfers: Vec<Transfer>,
    chunk: usize,
}

pub(in crate::linux) fn serve(
    offer: ReplayOffer,
    paste_target: Option<PasteTarget>,
    ready: SyncSender<Result<u32, ClipboardError>>,
) {
    match Owner::claim(offer, paste_target) {
        Ok(mut owner) => {
            if ready.send(Ok(owner.selection_window)).is_ok() {
                owner.run();
            }
        }
        Err(error) => {
            let _ = ready.send(Err(error));
        }
    }
}

impl Owner {
    fn claim(
        offer: ReplayOffer,
        paste_target: Option<PasteTarget>,
    ) -> Result<Self, ClipboardError> {
        let mut reader = Reader::open()?;
        reader.begin();
        let conn = &reader.conn;
        let data = offer
            .data
            .into_iter()
            .map(|(name, bytes)| Ok((atom(conn, name.as_bytes())?, bytes)))
            .collect::<Result<Representations, ClipboardError>>()?;
        let chunk = conn
            .maximum_request_bytes()
            .min(64 * 1024)
            .saturating_sub(32);
        if chunk == 0 {
            return Err(failed("X11 selection request size"));
        }
        let mut pending = VecDeque::new();
        let restore = if let Some(target) = paste_target {
            reader.sync_selection()?;
            let generation = reader.generation;
            let client = destination_client(&reader, target.window);
            let previous = client.and_then(|_| snapshot(&mut reader, generation).ok());
            reader.begin();
            reader.sync_selection()?;
            let monitor = reader.monitor;
            change_owner(&mut reader, monitor, Some(generation), &mut pending)?;
            client.zip(previous).map(|(client, previous)| Restore {
                previous,
                client,
                target,
                generation: reader.generation,
                expires: Instant::now() + PASTE_LIMIT,
                delivered: None,
            })
        } else {
            let monitor = reader.monitor;
            change_owner(&mut reader, monitor, None, &mut pending)?;
            None
        };
        Ok(Self {
            selection_window: reader.monitor,
            reader,
            data,
            restore,
            pending,
            transfers: Vec::new(),
            chunk,
        })
    }

    fn run(&mut self) {
        loop {
            self.reader.begin();
            let event = self
                .pending
                .pop_front()
                .map_or_else(|| self.reader.poll_event(), |event| Ok(Some(event)));
            match event {
                Ok(Some(Event::SelectionClear(event)))
                    if event.selection == self.reader.clipboard
                        && event.owner == self.selection_window
                        && event.response_type & 0x80 == 0 =>
                {
                    return;
                }
                Ok(Some(Event::SelectionRequest(event))) if event.response_type & 0x80 == 0 => {
                    self.reply(event);
                }
                Ok(Some(Event::PropertyNotify(event)))
                    if event.state == Property::DELETE && event.response_type & 0x80 == 0 =>
                {
                    self.advance(event.window, event.atom);
                }
                Ok(Some(Event::DestroyNotify(event))) if event.response_type & 0x80 == 0 => {
                    self.transfers
                        .retain(|transfer| transfer.requestor != event.window);
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    let stream = &self.reader.conn.stream().stream;
                    let next_restore = self.restore.as_ref().map(|restore| {
                        restore
                            .delivered
                            .filter(|_| self.transfers.is_empty())
                            .unwrap_or(restore.expires)
                            .min(restore.expires)
                    });
                    if let Some(deadline) = self
                        .transfers
                        .iter()
                        .map(|transfer| transfer.deadline)
                        .chain(next_restore)
                        .min()
                    {
                        if let Err(error) = wait(stream, PollFlags::IN, deadline)
                            && error.kind() != std::io::ErrorKind::TimedOut
                        {
                            return;
                        }
                    } else if let Err(error) = poll(&mut [PollFd::new(stream, PollFlags::IN)], None)
                        && error != rustix::io::Errno::INTR
                    {
                        return;
                    }
                }
                Err(_) => return,
            }
            let now = Instant::now();
            self.reader.begin();
            while let Some(index) = self
                .transfers
                .iter()
                .position(|transfer| transfer.deadline <= now)
            {
                self.finish_transfer(index);
            }
            self.restore_after_delivery(now);
            if self.selection_window == x11rb::NONE || self.reader.dead() {
                return;
            }
        }
    }

    fn restore_after_delivery(&mut self, now: Instant) {
        let Some(restore) = &self.restore else { return };
        if now >= restore.expires {
            self.restore = None;
        } else if self.transfers.is_empty() && restore.delivered.is_some_and(|when| now >= when) {
            let restore = self.restore.take().expect("pending restoration");
            let owner = if restore.previous.is_empty() {
                x11rb::NONE
            } else if let Ok(window) = make_window(&self.reader.conn, self.reader.root) {
                window
            } else {
                return;
            };
            if change_owner(
                &mut self.reader,
                owner,
                Some(restore.generation),
                &mut self.pending,
            )
            .is_ok()
            {
                self.selection_window = owner;
                self.data = restore.previous;
            } else if owner != x11rb::NONE {
                let _ = self.reader.conn.destroy_window(owner);
                let _ = self.reader.conn.flush();
            }
        }
    }

    fn reply(&mut self, request: SelectionRequestEvent) {
        if request.owner != self.selection_window || request.selection != self.reader.clipboard {
            return;
        }
        let property = if request.property == x11rb::NONE {
            request.target
        } else {
            request.property
        };
        let accepted = request.requestor != self.reader.monitor
            && property != x11rb::NONE
            && self.prepare_property(&request, property);
        let reply = SelectionNotifyEvent {
            response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property: if accepted { property } else { x11rb::NONE },
        };
        let conn = &self.reader.conn;
        let delivered = conn
            .send_event(false, request.requestor, EventMask::NO_EVENT, reply)
            .is_ok_and(|cookie| cookie.check().is_ok());
        if delivered
            && accepted
            && request.target != self.reader.targets
            && !self.transfers.iter().any(|transfer| {
                transfer.requestor == request.requestor && transfer.property == property
            })
        {
            self.record_delivery(request.requestor, request.target);
        }
    }

    fn record_delivery(&mut self, window: Window, target: Atom) {
        if self
            .data
            .first()
            .is_some_and(|(marker, _)| *marker == target)
        {
            return;
        }
        if let Some(restore) = &mut self.restore {
            restore.received(window);
        }
    }

    fn prepare_property(&mut self, request: &SelectionRequestEvent, property: Atom) -> bool {
        let conn = &self.reader.conn;
        let window = request.requestor;
        if self
            .transfers
            .iter()
            .any(|transfer| transfer.requestor == window && transfer.property == property)
        {
            return false;
        }
        if request.target == self.reader.targets {
            let mut advertised = vec![self.reader.targets];
            advertised.extend(self.data.iter().map(|(atom, _)| *atom));
            return conn
                .change_property32(
                    PropMode::REPLACE,
                    window,
                    property,
                    AtomEnum::ATOM,
                    &advertised,
                )
                .is_ok_and(|cookie| cookie.check().is_ok());
        }
        let Some(representation) = self
            .data
            .iter()
            .position(|(atom, _)| *atom == request.target)
        else {
            return false;
        };
        let data = &self.data[representation].1.0;
        if data.len() <= self.chunk {
            return conn
                .change_property8(PropMode::REPLACE, window, property, request.target, data)
                .is_ok_and(|cookie| cookie.check().is_ok());
        }
        if self.transfers.len() >= MAX_TRANSFERS
            || !conn
                .change_window_attributes(
                    window,
                    &ChangeWindowAttributesAux::new()
                        .event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
                )
                .is_ok_and(|cookie| cookie.check().is_ok())
        {
            return false;
        }
        if !conn
            .change_property32(
                PropMode::REPLACE,
                window,
                property,
                self.reader.incr,
                &[data.len() as u32],
            )
            .is_ok_and(|cookie| cookie.check().is_ok())
        {
            self.stop_observing(window);
            return false;
        }
        self.transfers.push(Transfer {
            requestor: window,
            property,
            target: request.target,
            representation,
            offset: 0,
            deadline: Instant::now() + TRANSFER_LIMIT,
        });
        true
    }

    fn advance(&mut self, window: Window, property: Atom) {
        let Some(index) = self
            .transfers
            .iter()
            .position(|transfer| transfer.requestor == window && transfer.property == property)
        else {
            return;
        };
        let transfer = &mut self.transfers[index];
        let data = &self.data[transfer.representation].1.0;
        let end = (transfer.offset + self.chunk).min(data.len());
        let bytes = &data[transfer.offset..end];
        let sent = self
            .reader
            .conn
            .change_property8(PropMode::REPLACE, window, property, transfer.target, bytes)
            .is_ok_and(|cookie| cookie.check().is_ok());
        if sent && !bytes.is_empty() {
            transfer.offset = end;
        } else {
            let target = transfer.target;
            self.finish_transfer(index);
            if sent {
                self.record_delivery(window, target);
            }
        }
    }

    fn finish_transfer(&mut self, index: usize) {
        let window = self.transfers.swap_remove(index).requestor;
        self.stop_observing(window);
    }

    fn stop_observing(&self, window: Window) {
        if !self
            .transfers
            .iter()
            .any(|transfer| transfer.requestor == window)
        {
            let conn = &self.reader.conn;
            if let Ok(cookie) = conn.change_window_attributes(
                window,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
            ) {
                let _ = cookie.check();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ClipboardContent;
    use crate::native::offer::{GNOME_FILES, URI_LIST};

    #[test]
    #[ignore = "sets CLIPBOARD; use a disposable Xvfb display with XFixes and XRes"]
    fn native_x11_paste_restores_unless_replaced() {
        let mut destination = Reader::open().unwrap();
        let receive = |reader: &mut Reader| {
            reader.probe().unwrap();
            let target = atom(&reader.conn, b"UTF8_STRING").unwrap();
            let window = make_window(&reader.conn, reader.root).unwrap();
            let result = reader.transfer(window, reader.generation, target, target, 8, 1024);
            reader.conn.destroy_window(window).unwrap().check().unwrap();
            result.map(|bytes| bytes.0.clone())
        };
        let text = |value: &str| ClipboardContent::text(value.to_owned());
        crate::linux::write(&text("before")).unwrap();
        let selection = crate::linux::write_x11(&text("snippet"), destination.monitor).unwrap();
        selection.mark_dispatched();
        assert_eq!(receive(&mut destination).unwrap(), b"snippet");
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if receive(&mut destination).is_ok_and(|bytes| bytes == b"before") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "previous selection did not return"
            );
            std::thread::sleep(Duration::from_millis(250));
        }

        let selection =
            crate::linux::write_x11(&text("another snippet"), destination.monitor).unwrap();
        selection.mark_dispatched();
        assert_eq!(receive(&mut destination).unwrap(), b"another snippet");
        crate::linux::write(&text("new independent copy")).unwrap();
        std::thread::sleep(DELIVERY_QUIET * 2);
        assert_eq!(receive(&mut destination).unwrap(), b"new independent copy");
    }

    #[test]
    #[ignore = "sets CLIPBOARD; use a disposable Xvfb display or desktop session"]
    fn native_x11_replay_round_trip() {
        fn receive(reader: &mut Reader, mime: &str, limit: usize) -> Vec<u8> {
            reader.probe().unwrap();
            let requestor = super::super::make_window(&reader.conn, reader.root).unwrap();
            let format = atom(&reader.conn, mime.as_bytes()).unwrap();
            let data = reader
                .transfer(requestor, reader.generation, format, format, 8, limit)
                .unwrap();
            reader
                .conn
                .destroy_window(requestor)
                .unwrap()
                .check()
                .unwrap();
            data.0.clone()
        }
        let mut reader = Reader::open().expect("disposable X11 display with XFixes");
        let text = "ANSA X11 transfer fixture é\n".repeat(6_000);
        crate::linux::write(&ClipboardContent::text(text.clone())).unwrap();
        // Larger than the owner chunk size: a real ICCCM INCR transfer.
        assert_eq!(
            receive(&mut reader, "UTF8_STRING", text.len()),
            text.as_bytes()
        );
        assert!(receive(&mut reader, REPLAY_MARKER, 16).is_empty());

        let paths = vec!["/tmp/é file".to_owned(), "/tmp/a folder".to_owned()];
        crate::linux::write(&ClipboardContent::file_list(paths)).unwrap();
        assert_eq!(
            receive(&mut reader, URI_LIST, 1024),
            b"file:///tmp/%C3%A9%20file\r\nfile:///tmp/a%20folder\r\n",
        );
        assert_eq!(
            receive(&mut reader, GNOME_FILES, 1024),
            b"copy\nfile:///tmp/%C3%A9%20file\nfile:///tmp/a%20folder",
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
