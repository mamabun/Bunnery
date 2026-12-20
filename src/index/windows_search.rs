//! Photo discovery through the Windows Search index.
//!
//! Windows keeps its index in `Windows.edb`, an ESE database that is locked by
//! the search service and must not be read directly. The supported way to query
//! it is the `Search.CollatorDSO` OLE DB provider over the `SystemIndex`
//! catalog, which is the same data File Explorer and the Photos app use. We ask
//! for `kind:picture` inside each pictures folder.
//!
//! When the service is stopped, a folder is outside the crawl scope, or the
//! query fails, the caller falls back to Bunnery's own index (see `scan.rs`).

use std::mem::offset_of;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::Search::{
    CSearchManager, DBACCESSOR_ROWDATA, DBBINDING, DBMEMOWNER_CLIENTOWNED, DBPARAMIO_NOTPARAM,
    DBPART_LENGTH, DBPART_STATUS, DBPART_VALUE, DBSTATUS_S_OK, DBTYPE_FILETIME, DBTYPE_UI4,
    DBTYPE_UI8, DBTYPE_WSTR, HACCESSOR, IAccessor, ICommandText, IDBCreateCommand,
    IDBCreateSession, IDBInitialize, IRowset, ISearchManager, ISearchQueryHelper,
};
use windows::core::{GUID, Interface, PCWSTR, PWSTR, w};

use crate::model::Photo;
use crate::util::wide;

const CLSID_COLLATOR_DSO: GUID = GUID::from_u128(0x9e175b8b_f52a_11d8_b9a5_505054503030);
const DBGUID_DEFAULT: GUID = GUID::from_u128(0xc8b521fb_5cf3_11ce_ade5_00aa0044773d);

/// Maximum number of rows we ask the index for, per folder.
const MAX_RESULTS: usize = 200_000;
/// Longest path we can receive in one column, in UTF-16 code units.
const PATH_CHARS: usize = 1024;
/// Rows fetched per round trip.
const CHUNK: usize = 1024;
/// The AQS query: items Windows classifies as pictures.
const QUERY: &str = "kind:picture";

fn ensure_com() {
    // COM must be initialized once on each thread that uses it. Several
    // indexer threads can run search queries, so a process-wide Once is not
    // enough.
    thread_local! {
        static COM_INIT: () = {
            // MTA is right for background worker threads.
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        };
    }
    COM_INIT.with(|_| {});
}

fn manager() -> windows::core::Result<ISearchManager> {
    unsafe { CoCreateInstance(&CSearchManager, None, CLSCTX_LOCAL_SERVER) }
}

/// True when `root` is inside the crawl scope of the Windows Search index.
pub fn is_indexed(root: &Path) -> bool {
    ensure_com();
    let result = (|| -> windows::core::Result<bool> {
        unsafe {
            let catalog = manager()?.GetCatalog(w!("SystemIndex"))?;
            let scope = catalog.GetCrawlScopeManager()?;
            let mut path = root.to_string_lossy().to_string();
            if !path.ends_with('\\') {
                path.push('\\');
            }
            let url = wide(&format!("file:///{path}"));
            Ok(scope.IncludedInCrawlScope(PCWSTR(url.as_ptr()))?.as_bool())
        }
    })();
    result.unwrap_or(false)
}

/// Let the Windows Search query helper turn our AQS query plus the folder
/// restriction into Windows Search SQL.
fn build_sql(root: &Path, query: &str) -> windows::core::Result<String> {
    unsafe {
        let catalog = manager()?.GetCatalog(w!("SystemIndex"))?;
        let helper: ISearchQueryHelper = catalog.GetQueryHelper()?;
        helper.SetQuerySelectColumns(w!(
            "System.ItemUrl,System.Photo.DateTaken,System.DateModified,System.Size,System.Image.HorizontalSize,System.Image.VerticalSize"
        ))?;
        let scope = root.to_string_lossy().replace('\'', "''");
        let restriction = wide(&format!("AND SCOPE='file:{scope}'"));
        helper.SetQueryWhereRestrictions(PCWSTR(restriction.as_ptr()))?;
        helper.SetQueryMaxResults(MAX_RESULTS as i32)?;
        let wide_query = wide(query);
        let sql: PWSTR = helper.GenerateSQLFromUserQuery(PCWSTR(wide_query.as_ptr()))?;
        let text = sql.to_string().unwrap_or_default();
        CoTaskMemFree(Some(sql.0 as *const _));
        Ok(text)
    }
}

/// Row buffer layout: one binding per column, each with value, length and status.
#[repr(C)]
struct RowBuffer {
    url: [u16; PATH_CHARS],
    url_len: usize,
    url_status: u32,
    taken: u64,
    taken_status: u32,
    modified: u64,
    modified_status: u32,
    size: u64,
    size_status: u32,
    width: u32,
    width_status: u32,
    height: u32,
    height_status: u32,
}

fn make_binding(
    ordinal: usize,
    ty: u16,
    value_off: usize,
    len_off: Option<usize>,
    status_off: usize,
    max_len: usize,
) -> DBBINDING {
    let mut parts = (DBPART_VALUE.0 | DBPART_STATUS.0) as u32;
    if len_off.is_some() {
        parts |= DBPART_LENGTH.0 as u32;
    }
    DBBINDING {
        iOrdinal: ordinal,
        obValue: value_off,
        obLength: len_off.unwrap_or(0),
        obStatus: status_off,
        dwPart: parts,
        dwMemOwner: DBMEMOWNER_CLIENTOWNED.0 as u32,
        eParamIO: DBPARAMIO_NOTPARAM.0 as u32,
        cbMaxLen: max_len,
        wType: ty,
        ..Default::default()
    }
}

/// The real file path from the index's `System.ItemUrl`
/// (`file:C:/Users/me/Pictures/a.jpg`, `file://server/share/a.jpg`).
fn path_of_item_url(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file:")?;
    let path = if let Some(local) = rest.strip_prefix("///") {
        local.replace('/', "\\")
    } else if let Some(unc) = rest.strip_prefix("//") {
        format!("\\\\{}", unc.replace('/', "\\"))
    } else {
        rest.replace('/', "\\")
    };
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// FILETIME (100 ns intervals since 1601 UTC) to Unix milliseconds.
fn filetime_to_unix_ms(ft: u64) -> i64 {
    const EPOCH_DIFF_100NS: i64 = 116_444_736_000_000_000;
    let value = ft as i64;
    if value <= EPOCH_DIFF_100NS {
        return 0;
    }
    (value - EPOCH_DIFF_100NS) / 10_000
}

fn status_ok(status: u32) -> bool {
    status == DBSTATUS_S_OK.0 as u32
}

fn parse_row(row: &RowBuffer) -> Option<Photo> {
    if !status_ok(row.url_status) {
        return None;
    }
    let byte_len = row.url_len.min(PATH_CHARS * 2) & !1;
    let units = &row.url[..byte_len / 2];
    let url = String::from_utf16_lossy(units);
    let url = url.trim_end_matches('\0');
    if url.is_empty() {
        return None;
    }
    let path = path_of_item_url(url)?;
    let taken = if status_ok(row.taken_status) {
        filetime_to_unix_ms(row.taken)
    } else {
        0
    };
    let modified = if status_ok(row.modified_status) {
        filetime_to_unix_ms(row.modified)
    } else {
        0
    };
    let size = if status_ok(row.size_status) {
        row.size
    } else {
        0
    };
    let width = if status_ok(row.width_status) {
        row.width
    } else {
        0
    };
    let height = if status_ok(row.height_status) {
        row.height
    } else {
        0
    };
    Some(Photo {
        path,
        date_taken: taken,
        date_modified: modified,
        size,
        width,
        height,
    })
}

/// Run the picture query over one folder through the index's OLE DB provider.
/// Photos are delivered in batches; returns the total row count.
pub fn search_root(
    root: &Path,
    query: &str,
    cancel: &AtomicBool,
    on_batch: &mut dyn FnMut(Vec<Photo>),
) -> Result<usize, String> {
    ensure_com();
    let build_started = std::time::Instant::now();
    let sql = build_sql(root, query).map_err(|e| format!("could not build the query: {e}"))?;
    let build_ms = build_started.elapsed().as_millis();
    crate::logging::info(format!("Windows Search SQL for {}: {sql}", root.display()));

    unsafe {
        let mut run = || -> windows::core::Result<usize> {
            let setup_started = std::time::Instant::now();
            let init: IDBInitialize =
                CoCreateInstance(&CLSID_COLLATOR_DSO, None, CLSCTX_INPROC_SERVER)?;
            init.Initialize()?;
            let session: IDBCreateCommand = init
                .cast::<IDBCreateSession>()?
                .CreateSession(None, &IDBCreateCommand::IID)?
                .cast()?;
            let command: ICommandText = session.CreateCommand(None, &ICommandText::IID)?.cast()?;
            let wide_sql = wide(&sql);
            command.SetCommandText(&DBGUID_DEFAULT, PCWSTR(wide_sql.as_ptr()))?;
            let setup_ms = setup_started.elapsed().as_millis();

            let execute_started = std::time::Instant::now();
            let mut rowset_unk: Option<windows::core::IUnknown> = None;
            command.Execute(None, &IRowset::IID, None, None, Some(&mut rowset_unk))?;
            let execute_ms = execute_started.elapsed().as_millis();
            let rowset: IRowset = rowset_unk
                .ok_or_else(|| {
                    windows::core::Error::from(windows::core::HRESULT(0x8000_4005u32 as i32))
                })?
                .cast()?;

            // Ordinals follow the order of SetQuerySelectColumns:
            // 1 ItemUrl, 2 DateTaken, 3 DateModified, 4 Size, 5 HorizontalSize, 6 VerticalSize.
            let accessor: IAccessor = rowset.cast()?;
            let bindings = [
                make_binding(
                    1,
                    DBTYPE_WSTR.0 as u16,
                    offset_of!(RowBuffer, url),
                    Some(offset_of!(RowBuffer, url_len)),
                    offset_of!(RowBuffer, url_status),
                    PATH_CHARS * 2,
                ),
                make_binding(
                    2,
                    DBTYPE_FILETIME.0 as u16,
                    offset_of!(RowBuffer, taken),
                    None,
                    offset_of!(RowBuffer, taken_status),
                    8,
                ),
                make_binding(
                    3,
                    DBTYPE_FILETIME.0 as u16,
                    offset_of!(RowBuffer, modified),
                    None,
                    offset_of!(RowBuffer, modified_status),
                    8,
                ),
                make_binding(
                    4,
                    DBTYPE_UI8.0 as u16,
                    offset_of!(RowBuffer, size),
                    None,
                    offset_of!(RowBuffer, size_status),
                    8,
                ),
                make_binding(
                    5,
                    DBTYPE_UI4.0 as u16,
                    offset_of!(RowBuffer, width),
                    None,
                    offset_of!(RowBuffer, width_status),
                    4,
                ),
                make_binding(
                    6,
                    DBTYPE_UI4.0 as u16,
                    offset_of!(RowBuffer, height),
                    None,
                    offset_of!(RowBuffer, height_status),
                    4,
                ),
            ];
            let mut accessor_handle = HACCESSOR::default();
            accessor.CreateAccessor(
                DBACCESSOR_ROWDATA.0 as u32,
                bindings.len(),
                bindings.as_ptr(),
                std::mem::size_of::<RowBuffer>(),
                &mut accessor_handle,
                None,
            )?;

            let words = std::mem::size_of::<RowBuffer>().div_ceil(8);
            let mut buffer: Vec<u64> = vec![0; words];
            let row_ptr = buffer.as_mut_ptr() as *const RowBuffer;
            let mut total = 0usize;
            let mut batch: Vec<Photo> = Vec::new();
            let mut handles_slot: [*mut usize; CHUNK] = [std::ptr::null_mut(); CHUNK];
            let mut fetch_ns = 0u128;
            let mut data_ns = 0u128;
            let mut parse_ns = 0u128;
            let mut release_ns = 0u128;
            let mut callback_ns = 0u128;
            let mut batches = 0usize;

            'rows: loop {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                handles_slot.fill(std::ptr::null_mut());
                let mut obtained = 0usize;
                let fetch_started = std::time::Instant::now();
                let step = rowset.GetNextRows(0, 0, &mut obtained, &mut handles_slot);
                fetch_ns += fetch_started.elapsed().as_nanos();
                if obtained == 0 {
                    break;
                }
                let handles_ptr = handles_slot[0];
                if handles_ptr.is_null() {
                    break;
                }
                // The provider allocates the handle array; release and free it after use.
                let handles = std::slice::from_raw_parts(handles_ptr, obtained);
                for &handle in handles {
                    buffer.fill(0);
                    let data_started = std::time::Instant::now();
                    let got = rowset
                        .GetData(
                            handle,
                            accessor_handle,
                            buffer.as_mut_ptr() as *mut core::ffi::c_void,
                        )
                        .is_ok();
                    data_ns += data_started.elapsed().as_nanos();
                    if got {
                        let parse_started = std::time::Instant::now();
                        if let Some(photo) = parse_row(&*row_ptr) {
                            batch.push(photo);
                            total += 1;
                        }
                        parse_ns += parse_started.elapsed().as_nanos();
                    }
                }
                let release_started = std::time::Instant::now();
                let _ = rowset.ReleaseRows(
                    obtained,
                    handles.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                CoTaskMemFree(Some(handles.as_ptr() as *const core::ffi::c_void));
                release_ns += release_started.elapsed().as_nanos();

                if batch.len() >= 256 {
                    let callback_started = std::time::Instant::now();
                    on_batch(std::mem::take(&mut batch));
                    callback_ns += callback_started.elapsed().as_nanos();
                    batches += 1;
                }
                if step.is_err() || total >= MAX_RESULTS {
                    break 'rows;
                }
            }
            if !batch.is_empty() {
                let callback_started = std::time::Instant::now();
                on_batch(batch);
                callback_ns += callback_started.elapsed().as_nanos();
                batches += 1;
            }
            let _ = accessor.ReleaseAccessor(accessor_handle, None);
            crate::logging::info(format!(
                "Windows Search profile for {}: build {} ms, setup {} ms, execute {} ms, fetch {} ms, GetData {} ms, parse {} ms, release {} ms, callbacks {} ms, rows {}, batches {}",
                root.display(),
                build_ms,
                setup_ms,
                execute_ms,
                fetch_ns / 1_000_000,
                data_ns / 1_000_000,
                parse_ns / 1_000_000,
                release_ns / 1_000_000,
                callback_ns / 1_000_000,
                total,
                batches
            ));
            Ok(total)
        };
        run().map_err(|e| e.message())
    }
}

/// Keep only photos whose file is still on disk. Large lists are checked in
/// parallel, because metadata calls on cloud-backed folders take a long time.
fn retain_existing(candidates: Vec<Photo>, cancel: &AtomicBool) -> (Vec<Photo>, usize) {
    if candidates.len() < 256 {
        let mut kept = Vec::with_capacity(candidates.len());
        let mut missing = 0usize;
        for photo in candidates {
            if photo.path.is_file() {
                kept.push(photo);
            } else {
                missing += 1;
            }
        }
        return (kept, missing);
    }

    // Group by folder and list each folder once. Checking every file with a
    // separate metadata call is slow on large libraries.
    let mut by_dir: std::collections::HashMap<PathBuf, Vec<Photo>> =
        std::collections::HashMap::new();
    for photo in candidates {
        let parent = photo
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        by_dir.entry(parent).or_default().push(photo);
    }
    let mut groups: Vec<(PathBuf, Vec<Photo>)> = by_dir.into_iter().collect();
    let parallelism = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let threads = (parallelism * 2).clamp(4, 16).min(groups.len().max(1));
    let chunk_size = groups.len().div_ceil(threads);
    std::thread::scope(|scope| {
        let handles: Vec<_> = groups
            .chunks_mut(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    let mut kept: Vec<Photo> = Vec::new();
                    let mut missing = 0usize;
                    for (dir, photos) in chunk.iter_mut() {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let listed: Option<std::collections::HashSet<String>> =
                            std::fs::read_dir(&*dir).ok().map(|entries| {
                                entries
                                    .flatten()
                                    .filter(|entry| {
                                        entry.file_type().map(|kind| kind.is_file()).unwrap_or(true)
                                    })
                                    .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
                                    .collect()
                            });
                        match listed {
                            Some(names) => {
                                for photo in std::mem::take(photos) {
                                    let exists = photo
                                        .path
                                        .file_name()
                                        .map(|name| {
                                            names.contains(&name.to_string_lossy().to_lowercase())
                                        })
                                        .unwrap_or(false);
                                    if exists {
                                        kept.push(photo);
                                    } else {
                                        missing += 1;
                                    }
                                }
                            }
                            None => {
                                // Folder could not be listed: check files directly.
                                for photo in std::mem::take(photos) {
                                    if photo.path.is_file() {
                                        kept.push(photo);
                                    } else {
                                        missing += 1;
                                    }
                                }
                            }
                        }
                    }
                    (kept, missing)
                })
            })
            .collect();
        let mut kept: Vec<Photo> = Vec::new();
        let mut missing = 0usize;
        for handle in handles {
            if let Ok((part, skipped)) = handle.join() {
                kept.extend(part);
                missing += skipped;
            }
        }
        (kept, missing)
    })
}

/// Query every pictures folder for photos that is inside the Windows Search
/// crawl scope. Returns `Err` when no folder could be queried or every query
/// failed, which tells the caller to use the local scan instead.
pub fn search_roots(
    roots: &[PathBuf],
    cancel: &AtomicBool,
    on_progress: &dyn Fn(usize),
) -> Result<Vec<Photo>, String> {
    search_roots_with(
        roots,
        QUERY,
        crate::util::is_image_path,
        cancel,
        on_progress,
    )
}

/// Query every pictures folder for videos through the Windows Search index.
pub fn search_video_roots(
    roots: &[PathBuf],
    cancel: &AtomicBool,
    on_progress: &dyn Fn(usize),
) -> Result<Vec<Photo>, String> {
    search_roots_with(
        roots,
        "kind:video",
        crate::util::is_video_path,
        cancel,
        on_progress,
    )
}

fn search_roots_with(
    roots: &[PathBuf],
    query: &str,
    supported: fn(&Path) -> bool,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(usize),
) -> Result<Vec<Photo>, String> {
    ensure_com();
    let mut all: Vec<Photo> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut indexed_roots = 0usize;
    let mut errors: Vec<String> = Vec::new();

    for root in roots {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let scope_started = std::time::Instant::now();
        let indexed = is_indexed(root);
        crate::logging::info(format!(
            "Windows Search: crawl scope check for {} took {} ms (indexed = {indexed})",
            root.display(),
            scope_started.elapsed().as_millis()
        ));
        if !indexed {
            crate::logging::info(format!(
                "Windows Search: {} is not in the crawl scope",
                root.display()
            ));
            errors.push(format!(
                "{} is outside the Windows Search scope",
                root.display()
            ));
            continue;
        }
        indexed_roots += 1;
        let started = std::time::Instant::now();
        let mut rows = 0usize;
        let mut unsupported = 0usize;
        let mut duplicates = 0usize;
        let mut last_report = 0usize;
        let mut candidates: Vec<Photo> = Vec::new();
        let result = search_root(root, query, cancel, &mut |batch| {
            for photo in batch {
                rows += 1;
                if !supported(&photo.path) {
                    unsupported += 1;
                    continue;
                }
                if !seen.insert(photo.id()) {
                    duplicates += 1;
                    continue;
                }
                candidates.push(photo);
            }
            if candidates.len() >= last_report + 50 {
                last_report = candidates.len();
                on_progress(last_report);
            }
        });
        let query_ms = started.elapsed().as_millis();
        match result {
            Ok(total) => {
                // The index can hold entries for files that were removed or moved
                // while the service was not watching. Stat in parallel: these
                // checks are slow when pictures live in cloud-backed folders.
                let check_started = std::time::Instant::now();
                let (existing, missing) = retain_existing(candidates, cancel);
                let check_ms = check_started.elapsed().as_millis();
                all.extend(existing);
                on_progress(all.len());
                crate::logging::info(format!(
                    "Windows Search: {total} rows from {} (query {query_ms} ms, file checks {check_ms} ms; {rows} read, {unsupported} unsupported, {duplicates} duplicates, {missing} missing on disk)",
                    root.display()
                ));
            }
            Err(e) => {
                crate::logging::warn(format!(
                    "Windows Search query failed for {}: {e}",
                    root.display()
                ));
                errors.push(e);
            }
        }
    }
    on_progress(all.len());

    if indexed_roots == 0 {
        return Err(if errors.is_empty() {
            "no folders to search".to_string()
        } else {
            errors.join("; ")
        });
    }
    if all.is_empty() && !errors.is_empty() {
        return Err(errors.join("; "));
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_urls_become_real_paths() {
        assert_eq!(
            path_of_item_url("file:C:/Users/me/Pictures/a b.jpg"),
            Some(PathBuf::from(r"C:\Users\me\Pictures\a b.jpg"))
        );
        assert_eq!(
            path_of_item_url("file:///C:/Users/x.png"),
            Some(PathBuf::from(r"C:\Users\x.png"))
        );
        assert_eq!(
            path_of_item_url("file://nas/share/x.jpg"),
            Some(PathBuf::from(r"\\nas\share\x.jpg"))
        );
        assert_eq!(path_of_item_url("mapi://nope"), None);
        assert_eq!(path_of_item_url("file:"), None);
    }

    #[test]
    fn retain_existing_lists_folders_in_parallel_and_drops_missing_files() {
        let dir = std::env::temp_dir().join(format!(
            "bunnery_retain_existing_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("trip");
        std::fs::create_dir_all(&sub).unwrap();
        let mut candidates = Vec::new();
        for i in 0..260 {
            let path = sub.join(format!("photo_{i}.jpg"));
            if i < 10 {
                std::fs::write(&path, b"x").unwrap();
            }
            candidates.push(Photo {
                path,
                date_taken: 0,
                date_modified: 1,
                size: 1,
                width: 1,
                height: 1,
            });
        }
        let cancel = AtomicBool::new(false);
        let (kept, missing) = retain_existing(candidates, &cancel);
        assert_eq!(kept.len(), 10);
        assert_eq!(missing, 250);
        assert!(kept.iter().all(|photo| photo.path.is_file()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn filetimes_convert_to_unix_ms() {
        assert_eq!(filetime_to_unix_ms(0), 0);
        // 1970-01-01T00:00:00Z is 116444736000000000 in FILETIME units.
        assert_eq!(filetime_to_unix_ms(116_444_736_000_000_000), 0);
        assert_eq!(filetime_to_unix_ms(116_444_736_000_000_000 + 10_000), 1);
    }

    #[test]
    #[ignore = "queries the real Windows Search index on this PC"]
    fn live_list_unsupported_pictures() {
        let cancel = AtomicBool::new(false);
        for root in crate::util::picture_roots() {
            let mut unsupported = Vec::new();
            let rows = search_root(&root, QUERY, &cancel, &mut |batch| {
                for photo in batch {
                    if !crate::util::is_image_path(&photo.path) {
                        unsupported.push(photo.path);
                    }
                }
            })
            .unwrap();
            println!(
                "{}: {rows} rows, {} unsupported",
                root.display(),
                unsupported.len()
            );
            for path in unsupported {
                println!("UNSUPPORTED {}", path.display());
            }
        }
    }

    #[test]
    #[ignore = "queries the real Windows Search index on this PC"]
    fn live_query_finds_pictures() {
        let roots = crate::util::picture_roots();
        let cancel = AtomicBool::new(false);
        let photos = search_roots(&roots, &cancel, &|_| {}).unwrap();
        println!("found {} photos via Windows Search", photos.len());
        for p in photos.iter().take(5) {
            println!(
                "{} | taken={} modified={} {}x{} size={}",
                p.path.display(),
                p.date_taken,
                p.date_modified,
                p.width,
                p.height,
                p.size
            );
        }
        assert!(!photos.is_empty());
    }
}
