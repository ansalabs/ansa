//! AppKit general pasteboard adapter.

use std::sync::Mutex;

use objc2::rc::{AutoreleasePool, Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardWriting, NSWorkspace};
use objc2_foundation::{NSArray, NSData, NSString};

use crate::native::offer::{
    self, Dialect, Format, MAX_BYTES, MAX_OFFER_TYPE_BYTES, MAX_OFFER_TYPES,
};
use crate::native::{NativeSerial, unchanged};
use crate::{
    CapturePolicy, ClipboardContent, ClipboardError, ClipboardSnapshot, ImageEncoding,
    MAX_SOURCE_APP_CHARS, SnapshotContent, SourceApp, SourceConfidence,
};

// Serialize observations so a delayed caller cannot move the counter mapping
// backwards and give a previously observed pasteboard generation a new ID.
static SERIAL: Mutex<NativeSerial> = Mutex::new(NativeSerial::new());

pub(crate) fn read(policy: Option<&CapturePolicy>) -> Result<ClipboardSnapshot, ClipboardError> {
    let mut serial = SERIAL.lock().map_err(|_| failed("pasteboard state"))?;
    autoreleasepool(|pool| {
        let board = NSPasteboard::generalPasteboard();
        let before = board.changeCount();
        let sequence = serial.observe(before);
        let source = frontmost_app(pool);
        let result = read_offer(&board, before, sequence, source.clone(), policy, pool);
        let mut snapshot = unchanged(before, board.changeCount(), result)?;
        // Treat a foreground switch as unknown, never as verified provenance.
        if source != frontmost_app(pool) {
            snapshot.source = None;
            snapshot.confidence = SourceConfidence::Unknown;
        }
        unchanged(before, board.changeCount(), Ok(snapshot))
    })
}

pub(crate) fn sequence() -> Result<u64, ClipboardError> {
    let mut serial = SERIAL.lock().map_err(|_| failed("pasteboard state"))?;
    Ok(autoreleasepool(|_| {
        serial.observe(NSPasteboard::generalPasteboard().changeCount())
    }))
}

pub(crate) fn write(content: &ClipboardContent) -> Result<(), ClipboardError> {
    let _serial = SERIAL.lock().map_err(|_| failed("pasteboard state"))?;
    autoreleasepool(|_| write_to(&NSPasteboard::generalPasteboard(), content))
}

fn write_to(board: &NSPasteboard, content: &ClipboardContent) -> Result<(), ClipboardError> {
    fn item(kind: &str, bytes: &[u8]) -> Result<Retained<NSPasteboardItem>, ClipboardError> {
        let item = NSPasteboardItem::new();
        if !item.setData_forType(&NSData::with_bytes(bytes), &NSString::from_str(kind)) {
            return Err(failed("prepare pasteboard item"));
        }
        Ok(item)
    }

    let items = match content {
        ClipboardContent::Text(text) if text.len() <= MAX_BYTES && !text.contains('\0') => {
            vec![item(offer::MAC_TEXT, text.as_bytes())?]
        }
        ClipboardContent::Image {
            bytes,
            encoding: ImageEncoding::Png,
            ..
        } if !bytes.is_empty() && bytes.len() <= crate::model::MAX_IMAGE_BYTES => {
            vec![item(offer::MAC_PNG, bytes)?]
        }
        ClipboardContent::FileList(paths)
            if !paths.is_empty() && paths.len() <= offer::MAX_FILES =>
        {
            let mut size = 0usize;
            let mut items = Vec::with_capacity(paths.len());
            for path in paths {
                let mut uri = offer::encode_file_url(path)?;
                size += uri.len();
                let result = if size > MAX_BYTES {
                    Err(offer::limit("pasteboard file URL bytes"))
                } else {
                    item(offer::MAC_FILE, uri.as_bytes())
                };
                crate::content::wipe_string(&mut uri);
                items.push(result?);
            }
            items
        }
        _ => {
            return Err(ClipboardError::InvalidArgument {
                reason: "clipboard representation is unsupported or exceeds the replay limits",
            });
        }
    };
    if !items[0].setData_forType(
        &NSData::with_bytes(&[]),
        &NSString::from_str(offer::REPLAY_MARKER),
    ) {
        return Err(failed("mark pasteboard replay"));
    }
    let writers: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = items
        .into_iter()
        .map(ProtocolObject::from_retained)
        .collect();
    let writers = NSArray::from_retained_slice(&writers);
    board.clearContents();
    if !board.writeObjects(&writers) {
        return Err(failed("write pasteboard selection"));
    }
    Ok(())
}

fn read_offer(
    board: &NSPasteboard,
    before: isize,
    sequence: u64,
    source: Option<SourceApp>,
    policy: Option<&CapturePolicy>,
    pool: AutoreleasePool<'_>,
) -> Result<ClipboardSnapshot, ClipboardError> {
    let mut types = Vec::new();
    if let Some(board_types) = board.types() {
        add_types(&mut types, &board_types, pool)?;
    }
    // Do not assume the board-level type list describes every item. A marker
    // on any item protects the entire offer, even if some other item is read.
    let items = board.pasteboardItems();
    if let Some(items) = &items {
        if items.count() > offer::MAX_FILES {
            return Err(offer::limit("pasteboard item count"));
        }
        for index in 0..items.count() {
            let item = items.objectAtIndex(index);
            add_types(&mut types, &item.types(), pool)?;
        }
    }

    offer::snapshot(
        Dialect::Mac,
        &types,
        sequence,
        source,
        policy,
        |format, name| {
            if board.changeCount() != before {
                return Err(ClipboardError::ClipboardChanged);
            }
            let kind = NSString::from_str(name);
            match format {
                Format::Text => {
                    let data = board
                        .dataForType(&kind)
                        .ok_or_else(|| failed("read pasteboard text"))?;
                    offer::text(bounded_data(&data, MAX_BYTES)?)
                }
                Format::Files => read_files(board, items.as_deref(), &kind),
                Format::Image(encoding) => {
                    let data = board
                        .dataForType(&kind)
                        .ok_or_else(|| failed("read pasteboard image"))?;
                    offer::image(bounded_data(&data, format.transfer_limit())?, encoding)
                }
                Format::UnsupportedImage => unreachable!("unsupported image is never requested"),
            }
        },
    )
}

fn add_types(
    types: &mut Vec<String>,
    advertised: &NSArray<NSString>,
    pool: AutoreleasePool<'_>,
) -> Result<(), ClipboardError> {
    if advertised.count() > MAX_OFFER_TYPES {
        return Err(offer::limit("pasteboard types per item"));
    }
    for index in 0..advertised.count() {
        let name = advertised.objectAtIndex(index);
        if name.len() > MAX_OFFER_TYPE_BYTES {
            return Err(offer::limit("pasteboard type bytes"));
        }
        // SAFETY: the retained type string and the active outer pool both
        // live for the borrow. Type names are only copied into bounded memory.
        offer::add_type(types, unsafe { name.to_str(pool) })?;
    }
    Ok(())
}

fn read_files(
    board: &NSPasteboard,
    items: Option<&NSArray<NSPasteboardItem>>,
    kind: &NSString,
) -> Result<SnapshotContent, ClipboardError> {
    let mut files = offer::Files::new();
    let mut found = false;
    if let Some(items) = items {
        for index in 0..items.count() {
            let item = items.objectAtIndex(index);
            let types = item.types();
            if !types.containsObject(kind) {
                continue;
            }
            let data = item
                .dataForType(kind)
                .ok_or_else(|| failed("read pasteboard file URL"))?;
            files.push(bounded_data(&data, MAX_BYTES)?)?;
            found = true;
        }
    }
    if !found {
        let data = board
            .dataForType(kind)
            .ok_or_else(|| failed("read pasteboard file URL"))?;
        files.push(bounded_data(&data, MAX_BYTES)?)?;
    }
    Ok(files.finish())
}

fn bounded_data(data: &NSData, limit: usize) -> Result<&[u8], ClipboardError> {
    if data.len() > limit {
        return Err(offer::limit("pasteboard representation bytes"));
    }
    // SAFETY: NSData returned by the pasteboard is immutable, is retained for
    // this borrow, and never crosses a thread or escapes its autorelease pool.
    Ok(unsafe { data.as_bytes_unchecked() })
}

fn frontmost_app(pool: AutoreleasePool<'_>) -> Option<SourceApp> {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    let bundle = app.bundleIdentifier()?;
    if bundle.len() > MAX_SOURCE_APP_CHARS {
        return None;
    }
    // SAFETY: bundle and the active pool both outlive this short borrow.
    SourceApp::new(unsafe { bundle.to_str(pool) })
}

fn failed(operation: &'static str) -> ClipboardError {
    ClipboardError::CaptureFailed { operation }
}

#[cfg(test)]
mod tests {
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::NSPasteboardWriting;

    use super::*;
    use crate::{CaptureGate, CaptureRejection, FilterOutcome, evaluate};

    #[test]
    #[ignore = "requires a real macOS desktop pasteboard server"]
    fn native_macos_replay_on_unique_pasteboard() {
        autoreleasepool(|pool| {
            let board = NSPasteboard::pasteboardWithUniqueName();
            let paths = vec!["/tmp/élan A".into(), "/tmp/folder B".into()];
            write_to(&board, &ClipboardContent::file_list(paths.clone())).unwrap();
            let items = board.pasteboardItems().unwrap();
            assert_eq!(items.count(), 2);
            assert!(matches!(
                &read_files(&board, Some(&items), &NSString::from_str(offer::MAC_FILE)).unwrap(),
                SnapshotContent::FileList(actual) if actual == &paths
            ));
            let snapshot = read_offer(&board, board.changeCount(), 1, None, None, pool).unwrap();
            assert!(snapshot.markers.exclude_from_monitor_processing);

            let text = "First line\nSecond line é";
            write_to(&board, &ClipboardContent::text(text)).unwrap();
            let copied = board
                .dataForType(&NSString::from_str(offer::MAC_TEXT))
                .unwrap();
            assert_eq!(bounded_data(&copied, MAX_BYTES).unwrap(), text.as_bytes());

            let mut png = std::io::Cursor::new(Vec::new());
            image::DynamicImage::new_rgba8(3, 2)
                .write_to(&mut png, image::ImageFormat::Png)
                .unwrap();
            let png = png.into_inner();
            write_to(&board, &ClipboardContent::image(png.clone(), 3, 2)).unwrap();
            let copied = board
                .dataForType(&NSString::from_str(offer::MAC_PNG))
                .unwrap();
            assert_eq!(bounded_data(&copied, MAX_BYTES).unwrap(), png);
            board.clearContents();
        });
    }

    #[test]
    #[ignore = "requires a real macOS desktop pasteboard server"]
    fn native_macos_unique_pasteboard_fixtures() {
        autoreleasepool(|pool| {
            let board = NSPasteboard::pasteboardWithUniqueName();
            board.clearContents();
            let kind = NSString::from_str(offer::MAC_TEXT);
            let value = NSString::from_str("Ansa native text fixture é");
            assert!(board.setString_forType(&value, &kind));
            let serial = board.changeCount();
            assert!(matches!(
                &read_offer(&board, serial, 1, None, None, pool).unwrap().content,
                SnapshotContent::Text(text) if text == "Ansa native text fixture é"
            ));

            board.clearContents();
            let file_kind = NSString::from_str(offer::MAC_FILE);
            let first = NSPasteboardItem::new();
            let second = NSPasteboardItem::new();
            assert!(
                first.setString_forType(&NSString::from_str("file:///tmp/fixture-a"), &file_kind)
            );
            assert!(
                second
                    .setString_forType(&NSString::from_str("file:///tmp/fixture%20b"), &file_kind)
            );
            let items = NSArray::<ProtocolObject<dyn NSPasteboardWriting>>::from_retained_slice(&[
                ProtocolObject::from_retained(first),
                ProtocolObject::from_retained(second),
            ]);
            assert!(board.writeObjects(&items));
            let serial = board.changeCount();
            assert!(matches!(
                &read_offer(&board, serial, 2, None, None, pool).unwrap().content,
                SnapshotContent::FileList(paths) if paths == &["/tmp/fixture-a", "/tmp/fixture b"]
            ));

            for marker in [
                "org.nspasteboard.ConcealedType",
                "org.nspasteboard.TransientType",
                "org.nspasteboard.AutoGeneratedType",
            ] {
                board.clearContents();
                let text = NSPasteboardItem::new();
                assert!(text.setString_forType(&value, &kind));
                let metadata = NSPasteboardItem::new();
                assert!(
                    metadata.setData_forType(&NSData::with_bytes(&[]), &NSString::from_str(marker))
                );
                let items =
                    NSArray::<ProtocolObject<dyn NSPasteboardWriting>>::from_retained_slice(&[
                        ProtocolObject::from_retained(text),
                        ProtocolObject::from_retained(metadata),
                    ]);
                assert!(board.writeObjects(&items));
                let serial = board.changeCount();
                let snapshot = read_offer(&board, serial, 3, None, None, pool).unwrap();
                assert_eq!(snapshot.byte_len(), 0);
                assert_eq!(
                    evaluate(&snapshot, &CapturePolicy::default(), CaptureGate::default()),
                    FilterOutcome::Reject(CaptureRejection::MonitorProcessingExcluded)
                );
            }
            board.clearContents();
        });
    }
}
