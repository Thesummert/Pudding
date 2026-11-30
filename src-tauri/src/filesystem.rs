use serde::Serialize;
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::{Duration, Instant, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) is_dir: bool,
    pub(crate) is_app: bool,
    pub(crate) is_symlink: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) link_target: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) link_unavailable: bool,
    pub(crate) size: u64,
    pub(crate) modified: Option<u64>,
    pub(crate) hidden: bool,
    pub(crate) extension: String,
    pub(crate) metadata_pending: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryListing {
    path: String,
    parent: Option<String>,
    pub(crate) entries: Vec<FileEntry>,
    skipped: usize,
}

#[derive(Serialize)]
pub struct Place {
    id: String,
    name: String,
    path: String,
}

#[derive(Serialize)]
pub struct AppInfo {
    home: String,
    platform: String,
    places: Vec<Place>,
    roots: Vec<crate::volumes::Volume>,
}

pub(crate) fn display(path: &Path) -> String {
    // Canonical Windows paths may use a verbatim prefix. Keep that prefix internally
    // for long-path support, but present ordinary paths to the webview and user.
    let text = path.to_string_lossy();
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()
    }
}

fn io_error(action: &str, path: &Path, error: io::Error) -> String {
    format!("{action}「{}」：{error}", display(path))
}

pub fn resolve_directory(path: &str) -> Result<PathBuf> {
    let expanded = if path == "~" || path.starts_with("~/") || path.starts_with("~\\") {
        dirs::home_dir()
            .ok_or("无法定位主文件夹")?
            .join(path.get(2..).unwrap_or(""))
    } else {
        PathBuf::from(path)
    };
    if !expanded.is_absolute() {
        return Err("请输入绝对路径，或使用 ~ 表示主文件夹".into());
    }
    let canonical = fs::canonicalize(&expanded).map_err(|e| io_error("无法访问", &expanded, e))?;
    if !canonical.is_dir() {
        return Err("此路径不是文件夹".into());
    }
    Ok(canonical)
}

// Count file contents only, without following nested symbolic links.
pub fn directory_size(path: &str) -> Result<u64> {
    let root = resolve_directory(path)?;
    let mut pending = vec![root];
    let mut total = 0u64;
    while let Some(directory) = pending.pop() {
        for item in fs::read_dir(&directory).map_err(|e| io_error("无法读取", &directory, e))? {
            let item = item.map_err(|e| io_error("无法读取", &directory, e))?;
            let path = item.path();
            let metadata =
                fs::symlink_metadata(&path).map_err(|e| io_error("无法读取", &path, e))?;
            if metadata.is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                pending.push(path);
            } else if metadata.is_file() {
                total = total
                    .checked_add(metadata.len())
                    .ok_or("文件夹大小超出计算范围")?;
            }
        }
    }
    Ok(total)
}

pub fn app_info() -> Result<AppInfo> {
    let home = dirs::home_dir().ok_or("无法定位主文件夹")?;
    let candidates = [
        ("home", "主文件夹", Some(home.clone())),
        ("desktop", "桌面", dirs::desktop_dir()),
        ("documents", "文档", dirs::document_dir()),
        ("downloads", "下载", dirs::download_dir()),
        ("pictures", "图片", dirs::picture_dir()),
        ("music", "音乐", dirs::audio_dir()),
        ("videos", "视频", dirs::video_dir()),
    ];
    let places = candidates
        .into_iter()
        .filter_map(|(id, name, path)| {
            path.filter(|p| p.is_dir()).map(|p| Place {
                id: id.into(),
                name: name.into(),
                path: display(&p),
            })
        })
        .collect();
    let roots = crate::volumes::list().unwrap_or_else(|_| crate::volumes::fallback());
    Ok(AppInfo {
        home: display(&home),
        platform: std::env::consts::OS.into(),
        places,
        roots,
    })
}

pub fn read_directory(path: &str) -> Result<DirectoryListing> {
    read_directory_impl(path, true)
}

pub fn folder_preview(path: &str, hidden: bool) -> Result<Vec<FileEntry>> {
    let directory = resolve_directory(path)?;
    let reader = fs::read_dir(&directory).map_err(|e| io_error("无法读取", &directory, e))?;
    Ok(reader
        .filter_map(|item| item.ok())
        .filter_map(|item| directory_entry(&item))
        .filter(|entry| hidden || !entry.hidden)
        .take(4)
        .collect())
}

#[cfg(test)]
mod folder_preview_tests {
    use super::*;

    #[test]
    fn limits_entries_and_respects_hidden_setting() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".hidden"), "").unwrap();
        for index in 0..6 {
            fs::write(dir.path().join(format!("file{index}")), "").unwrap();
        }
        let path = display(dir.path());
        let visible = folder_preview(&path, false).unwrap();
        assert_eq!(visible.len(), 4);
        assert!(visible.iter().all(|entry| !entry.hidden));
        fs::remove_file(dir.path().join("file0")).unwrap();
        fs::remove_file(dir.path().join("file1")).unwrap();
        fs::remove_file(dir.path().join("file2")).unwrap();
        fs::remove_file(dir.path().join("file3")).unwrap();
        assert!(folder_preview(&path, true)
            .unwrap()
            .iter()
            .any(|entry| entry.hidden));
    }
}

pub fn read_directory_full(path: &str) -> Result<DirectoryListing> {
    read_directory_impl(path, false)
}

#[cfg(target_os = "macos")]
fn is_smb_directory(path: &Path) -> bool {
    use std::{
        ffi::{CStr, CString},
        os::unix::ffi::OsStrExt,
    };
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: statfs writes the entire statfs structure on success.
    if unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return false;
    }
    let stat = unsafe { stat.assume_init() };
    // SAFETY: macOS provides f_fstypename as a NUL-terminated array.
    unsafe { CStr::from_ptr(stat.f_fstypename.as_ptr()) }.to_bytes() == b"smbfs"
}

#[cfg(not(target_os = "macos"))]
fn is_smb_directory(_path: &Path) -> bool {
    false
}

fn read_directory_impl(path: &str, allow_lazy: bool) -> Result<DirectoryListing> {
    let directory = resolve_directory(path)?;
    let reader = fs::read_dir(&directory).map_err(|e| io_error("无法读取", &directory, e))?;
    // Enumerate first, then bound concurrent metadata requests. On network
    // mounts a serial stat per entry adds one round trip to every file.
    let mut skipped = 0;
    let mut seen = std::collections::HashSet::new();
    let items: Vec<_> = reader
        .filter_map(|item| match item {
            Ok(entry) if seen.insert(entry.file_name()) => Some(entry),
            Ok(_) => None,
            Err(_) => {
                skipped += 1;
                None
            }
        })
        .collect();
    let lazy = allow_lazy && items.len() >= 128 && is_smb_directory(&directory);
    let workers = if items.len() >= 64 { 8 } else { 1 };
    let chunk_size = items.len().div_ceil(workers).max(1);
    let groups = std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|entry| {
                            if lazy {
                                directory_entry_basic(entry)
                            } else {
                                directory_entry(entry)
                            }
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("directory metadata worker panicked"))
            .collect::<Vec<_>>()
    });
    let mut entries = Vec::with_capacity(items.len());
    for group in groups {
        for entry in group {
            match entry {
                Some(entry) => entries.push(entry),
                None => skipped += 1,
            }
        }
    }
    Ok(DirectoryListing {
        path: display(&directory),
        parent: directory.parent().map(display),
        entries,
        skipped,
    })
}

pub(crate) fn is_application_bundle(path: &Path) -> bool {
    cfg!(target_os = "macos")
        && path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
        && path.join("Contents/Info.plist").is_file()
}

fn directory_entry(entry: &fs::DirEntry) -> Option<FileEntry> {
    let path = entry.path();
    // DirEntry::metadata can reuse the directory enumeration's attributes on
    // Windows and, like symlink_metadata, does not follow symbolic links.
    Some(entry_details(
        &path,
        entry.file_name().to_string_lossy().into_owned(),
        &entry.metadata().ok()?,
    ))
}

fn extension(path: &Path) -> String {
    path.extension()
        .map(|value| value.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn entry_details(path: &Path, name: String, link_metadata: &fs::Metadata) -> FileEntry {
    let is_symlink = link_metadata.is_symlink();
    let mut link_target = None;
    let mut resolved = None;
    if is_symlink {
        link_target = fs::read_link(path).ok().map(|target| display(&target));
        resolved = fs::canonicalize(path)
            .and_then(|target| fs::metadata(&target).map(|metadata| (target, metadata)))
            .ok();
    }
    let (effective_path, metadata) = resolved
        .as_ref()
        .map_or((path, link_metadata), |(target, metadata)| {
            (target.as_path(), metadata)
        });
    let hidden = name.starts_with('.');
    #[cfg(windows)]
    let hidden = {
        use std::os::windows::fs::MetadataExt;
        hidden || link_metadata.file_attributes() & 0x2 != 0
    };
    FileEntry {
        hidden,
        name,
        path: display(path),
        is_dir: metadata.is_dir(),
        is_app: metadata.is_dir() && is_application_bundle(effective_path),
        is_symlink,
        link_target,
        link_unavailable: is_symlink && resolved.is_none(),
        size: if metadata.is_dir() { 0 } else { metadata.len() },
        modified: metadata
            .modified()
            .ok()
            .and_then(|v| v.duration_since(UNIX_EPOCH).ok())
            .map(|v| v.as_secs()),
        metadata_pending: false,
        extension: extension(effective_path),
    }
}

fn directory_entry_basic(entry: &fs::DirEntry) -> Option<FileEntry> {
    let kind = entry.file_type().ok()?;
    if kind.is_symlink() {
        return directory_entry(entry);
    }
    let path = entry.path();
    let name = entry.file_name().to_string_lossy().to_string();
    Some(FileEntry {
        hidden: name.starts_with('.'),
        name,
        path: display(&path),
        is_dir: kind.is_dir(),
        is_app: kind.is_dir() && is_application_bundle(&path),
        is_symlink: false,
        link_target: None,
        link_unavailable: false,
        size: 0,
        modified: None,
        metadata_pending: true,
        extension: extension(&path),
    })
}

pub fn read_entry_details(directory: &str, names: Vec<String>) -> Result<Vec<FileEntry>> {
    if names.len() > 64 {
        return Err("一次读取的项目过多".into());
    }
    let directory = resolve_directory(directory)?;
    let mut paths = Vec::with_capacity(names.len());
    for name in names {
        let mut parts = Path::new(&name).components();
        if !matches!(parts.next(), Some(Component::Normal(_))) || parts.next().is_some() {
            return Err("无效的项目名称".into());
        }
        paths.push(directory.join(name));
    }
    let chunk_size = paths.len().div_ceil(4).max(1);
    Ok(std::thread::scope(|scope| {
        let handles: Vec<_> = paths
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .filter_map(|path| {
                            let metadata = fs::symlink_metadata(path).ok()?;
                            let name = path.file_name()?.to_string_lossy().into_owned();
                            Some(entry_details(path, name, &metadata))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("directory metadata worker panicked"))
            .collect()
    }))
}

pub fn validate_name(name: &str) -> Result<()> {
    let mut components = Path::new(name).components();
    let valid_component =
        matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none();
    let base = name.split('.').next().unwrap_or("").to_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&base.as_str())
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && matches!(base.as_bytes()[3], b'1'..=b'9'));
    if name.trim().is_empty()
        || !valid_component
        || name.ends_with(['.', ' '])
        || reserved
        || name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
    {
        return Err(
            "名称无效：请使用单个名称，避免特殊字符、系统保留名称及末尾的空格或句点".into(),
        );
    }
    Ok(())
}

fn exists(path: &Path) -> bool {
    // Includes dangling symlinks, which must never be overwritten.
    fs::symlink_metadata(path).is_ok()
}

pub fn create_folder(parent: &str, name: &str) -> Result<String> {
    validate_name(name)?;
    let path = resolve_directory(parent)?.join(name);
    fs::create_dir(&path).map_err(|e| io_error("无法创建文件夹", &path, e))?;
    Ok(display(&path))
}

pub fn create_file(parent: &str, name: &str) -> Result<String> {
    validate_name(name)?;
    let path = resolve_directory(parent)?.join(name);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                "已存在同名项目，请使用其他名称".to_string()
            } else {
                io_error("无法创建文件", &path, error)
            }
        })?;
    Ok(display(&path))
}

fn checked_source(path: &str) -> Result<PathBuf> {
    checked_source_metadata(path).map(|(path, _)| path)
}

fn checked_source_metadata(path: &str) -> Result<(PathBuf, fs::Metadata)> {
    let path = PathBuf::from(path);
    if !path.is_absolute() || path.file_name().is_none() {
        return Err("无法操作文件系统根目录或相对路径".into());
    }
    // Canonicalize the parent, preserving the entry itself when it is a symlink.
    let parent = path.parent().ok_or("无法操作此路径")?;
    let source = resolve_directory(&display(parent))?.join(path.file_name().unwrap());
    let metadata = fs::symlink_metadata(&source).map_err(|e| io_error("无法访问", &source, e))?;
    Ok((source, metadata))
}

pub fn rename_entry(path: &str, name: &str) -> Result<String> {
    validate_name(name)?;
    let source = checked_source(path)?;
    let destination = source.with_file_name(name);
    if source == destination {
        return Ok(display(&source));
    }
    if exists(&destination) {
        return Err("已存在同名项目，请使用其他名称".into());
    }
    crate::rename::exclusive(&source, &destination)
        .map_err(|e| io_error("无法重命名", &source, e))?;
    Ok(display(&destination))
}

#[cfg(target_os = "linux")]
fn is_gvfs_no_chmod_path(path: &Path, gvfs_root: &Path) -> bool {
    path.strip_prefix(gvfs_root)
        .ok()
        .and_then(|relative| relative.components().next())
        .is_some_and(|component| {
            component
                .as_os_str()
                .to_string_lossy()
                .starts_with("smb-share:")
                || component.as_os_str().to_string_lossy().starts_with("mtp:")
        })
}

#[cfg(target_os = "linux")]
fn is_cifs_mount(path: &Path) -> bool {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: path is NUL-terminated and statfs initializes stat on success.
    if unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return false;
    }
    let fs_type = unsafe { stat.assume_init() }.f_type as u64;
    // Linux CIFS_MAGIC_NUMBER and SMB2_MAGIC_NUMBER.
    fs_type == 0xff53_4d42 || fs_type == 0xfe53_4d42
}

fn preserve_copy_permissions(destination: &Path) -> bool {
    #[cfg(target_os = "macos")]
    if let Some(home) = dirs::home_dir() {
        let root = home.join("Library/CloudStorage");
        let root = fs::canonicalize(&root).unwrap_or(root);
        if destination.starts_with(root) {
            return false;
        }
    }
    #[cfg(target_os = "linux")]
    {
        if is_cifs_mount(destination) {
            return false;
        }
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
            let root = PathBuf::from(runtime).join("gvfs");
            let root = fs::canonicalize(&root).unwrap_or(root);
            if is_gvfs_no_chmod_path(destination, &root) {
                return false;
            }
        }
    }
    let _ = destination;
    true
}

fn copy_symlink(source: &Path, destination: &Path, kind: fs::FileType) -> Result<()> {
    let target = fs::read_link(source).map_err(|e| io_error("无法读取链接目标", source, e))?;
    #[cfg(unix)]
    let result = {
        let _ = kind;
        std::os::unix::fs::symlink(target, destination)
    };
    #[cfg(windows)]
    let result = {
        use std::os::windows::fs::{symlink_dir, symlink_file, FileTypeExt};
        if kind.is_symlink_dir() {
            symlink_dir(target, destination)
        } else {
            symlink_file(target, destination)
        }
    };
    result.map_err(|e| io_error("无法创建符号链接", destination, e))
}

fn copy_entry(source: &Path, destination: &Path, progress: &mut dyn FnMut(u64)) -> Result<()> {
    let metadata = fs::symlink_metadata(source).map_err(|e| io_error("无法读取", source, e))?;
    if metadata.is_symlink() {
        return copy_symlink(source, destination, metadata.file_type());
    }
    if metadata.is_dir() {
        fs::create_dir(destination).map_err(|e| io_error("无法创建", destination, e))?;
        let result = (|| {
            for entry in fs::read_dir(source).map_err(|e| io_error("无法读取", source, e))? {
                let entry = entry.map_err(|e| io_error("无法读取目录项目", source, e))?;
                copy_entry(
                    &entry.path(),
                    &destination.join(entry.file_name()),
                    progress,
                )?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(destination);
        }
        result
    } else if metadata.is_file() {
        let mut input = fs::File::open(source).map_err(|e| io_error("无法读取", source, e))?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)
            .map_err(|e| io_error("无法创建", destination, e))?;
        let result = (|| -> io::Result<()> {
            let mut buffer = [0u8; 128 * 1024];
            loop {
                let count = input.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                output.write_all(&buffer[..count])?;
                progress(count as u64);
            }
            Ok(())
        })();
        if let Err(error) = result {
            drop(output);
            let _ = fs::remove_file(destination);
            return Err(io_error("无法复制", source, error));
        }
        // File providers, GVfs and SMB mounts may not support chmod.
        if preserve_copy_permissions(destination) {
            if let Err(error) = fs::set_permissions(destination, metadata.permissions()) {
                drop(output);
                let _ = fs::remove_file(destination);
                return Err(io_error("无法设置权限", destination, error));
            }
        }
        Ok(())
    } else {
        Err(format!("暂不支持复制特殊文件：{}", display(source)))
    }
}

fn transfer_sources(paths: &[String], destination: &str) -> Result<(PathBuf, Vec<PathBuf>)> {
    if paths.is_empty() {
        return Err("请选择文件或文件夹".into());
    }
    let destination = resolve_directory(destination)?;
    let mut sources = Vec::new();
    for path in paths {
        let source = checked_source(path)?;
        if destination.starts_with(&source) {
            return Err("不能将文件夹放入其自身或子文件夹".into());
        }
        if sources.contains(&source) {
            return Err("不能重复操作同一项目".into());
        }
        sources.push(source);
    }
    Ok((destination, sources))
}

pub fn transfer_conflicts(paths: Vec<String>, destination: &str) -> Result<Vec<String>> {
    let (destination, sources) = transfer_sources(&paths, destination)?;
    let mut targets = Vec::new();
    let mut conflicts = Vec::new();
    for source in sources {
        let target = destination.join(source.file_name().ok_or("无法操作根目录")?);
        if exists(&target) || targets.contains(&target) {
            conflicts.push(display(&target));
        }
        targets.push(target);
    }
    Ok(conflicts)
}

fn unique_target(target: &Path, reserved: &[PathBuf]) -> PathBuf {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let is_dir = fs::symlink_metadata(target).is_ok_and(|m| m.is_dir());
    let (stem, extension) = if !is_dir && !name.starts_with('.') {
        name.rsplit_once('.')
            .map_or((name.as_ref(), ""), |(stem, ext)| {
                (stem, &name[stem.len()..stem.len() + ext.len() + 1])
            })
    } else {
        (name.as_ref(), "")
    };
    for index in 1u64.. {
        let candidate = target.with_file_name(format!(
            "{stem} 副本{}{extension}",
            if index == 1 {
                String::new()
            } else {
                format!(" {index}")
            }
        ));
        if !exists(&candidate) && !reserved.contains(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

fn remove_entry(path: &Path) -> std::io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if metadata.file_type().is_symlink_dir() {
            return fs::remove_dir(path);
        }
    }
    if metadata.is_dir() && !metadata.is_symlink() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

fn transfer_one(
    source: &Path,
    target: &Path,
    mode: &str,
    progress: &mut dyn FnMut(u64),
) -> Result<()> {
    if mode == "cut" {
        crate::rename::exclusive(source, target)
            .map_err(|e| io_error("无法移动（跨磁盘移动请先复制再移入回收站）", source, e))
    } else {
        copy_entry(source, target, progress)
    }
}

#[cfg(test)]
pub fn transfer_entries_with_policy(
    paths: Vec<String>,
    destination: &str,
    mode: &str,
    policy: &str,
    confirmed: Vec<String>,
) -> Result<Vec<String>> {
    transfer_entries_with_progress(paths, destination, mode, policy, confirmed, |_, _| {})
}

fn transfer_size(path: &Path) -> io::Result<u64> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_symlink() {
        return Ok(0);
    }
    if metadata.is_file() {
        return Ok(metadata.len());
    }
    if !metadata.is_dir() {
        return Ok(0);
    }
    fs::read_dir(path)?.try_fold(0u64, |total, entry| {
        Ok(total.saturating_add(transfer_size(&entry?.path())?))
    })
}

pub fn transfer_entries_with_progress(
    paths: Vec<String>,
    destination: &str,
    mode: &str,
    policy: &str,
    confirmed: Vec<String>,
    mut report: impl FnMut(u64, Option<u64>),
) -> Result<Vec<String>> {
    if mode != "copy" && mode != "cut" {
        return Err("未知文件操作".into());
    }
    if !["reject", "replace", "keep"].contains(&policy) {
        return Err("未知冲突处理方式".into());
    }
    let (destination, sources) = transfer_sources(&paths, destination)?;
    let mut plan = Vec::new();
    let mut reserved = Vec::new();
    let all_sources = sources.clone();
    for source in sources {
        let mut target = destination.join(source.file_name().ok_or("无法操作根目录")?);
        let conflict = exists(&target) || reserved.contains(&target);
        if conflict {
            match policy {
                "keep" => target = unique_target(&target, &reserved),
                "replace"
                    if !all_sources.contains(&target)
                        && !reserved.contains(&target)
                        && confirmed.contains(&display(&target)) => {}
                _ => return Err(format!("目标中已存在「{}」，操作未开始", display(&target))),
            }
        }
        reserved.push(target.clone());
        plan.push((source, target, conflict && policy == "replace"));
    }
    let total = if mode == "copy" {
        plan.iter()
            .try_fold(0u64, |sum, (source, _, _)| {
                transfer_size(source).map(|size| sum.saturating_add(size))
            })
            .ok()
    } else {
        Some(plan.len() as u64)
    };
    let mut done = 0u64;
    let mut last_report = Instant::now();
    report(done, total);
    let mut completed = Vec::new();
    for (source, target, replace) in plan {
        // Move the existing entry aside first, so a failed operation can restore it.
        let backup = if replace && exists(&target) {
            let backup = unique_target(
                &target.with_file_name(format!(".pudding-backup-{}", std::process::id())),
                &reserved,
            );
            if let Err(e) = crate::rename::exclusive(&target, &backup) {
                return Err(format!(
                    "{}。已完成 {} 个项目",
                    io_error("无法暂存目标", &target, e),
                    completed.len()
                ));
            }
            Some(backup)
        } else {
            None
        };
        if let Err(error) = transfer_one(&source, &target, mode, &mut |bytes| {
            done = done.saturating_add(bytes);
            if last_report.elapsed() >= Duration::from_millis(100) {
                report(done, total);
                last_report = Instant::now();
            }
        }) {
            let restore = backup
                .as_ref()
                .and_then(|backup| {
                    crate::rename::exclusive(backup, &target)
                        .err()
                        .map(|e| format!("；原目标保存在「{}」，恢复失败：{e}", display(backup)))
                })
                .unwrap_or_default();
            return Err(format!(
                "{error}。已完成 {} 个项目，请刷新查看{restore}",
                completed.len()
            ));
        }
        if let Some(backup) = backup {
            if let Err(e) = remove_entry(&backup) {
                return Err(format!(
                    "已完成替换，但无法清理原目标「{}」：{e}。请刷新查看",
                    display(&backup)
                ));
            }
        }
        completed.push(display(&target));
        if mode == "cut" {
            done += 1;
        }
        report(done, total);
    }
    Ok(completed)
}

#[cfg(test)]
fn transfer_entries(paths: Vec<String>, destination: &str, mode: &str) -> Result<Vec<String>> {
    transfer_entries_with_policy(paths, destination, mode, "reject", vec![])
}

pub fn trash_entries(paths: Vec<String>) -> Result<()> {
    if paths.is_empty() {
        return Err("请选择要移入回收站的项目".into());
    }
    let checked: Vec<_> = paths
        .iter()
        .map(|p| checked_source(p))
        .collect::<Result<_>>()?;
    trash::delete_all(&checked).map_err(|e| format!("无法移入回收站：{e}。请刷新确认项目状态"))
}

pub fn delete_entries(paths: Vec<String>) -> Result<()> {
    if paths.is_empty() {
        return Err("请选择要永久删除的项目".into());
    }
    let checked: Vec<_> = paths
        .iter()
        .map(|p| checked_source(p))
        .collect::<Result<_>>()?;
    for (index, path) in checked.iter().enumerate() {
        if let Err(error) = remove_entry(path) {
            return Err(format!(
                "{}。已永久删除 {index} 个项目，请刷新确认项目状态",
                io_error("无法永久删除", path, error)
            ));
        }
    }
    Ok(())
}

pub fn openable_path(path: &str) -> Result<String> {
    let path = checked_source(path)?;
    Ok(display(&path))
}

pub(crate) fn resolved_source(path: &str) -> Result<PathBuf> {
    let (path, metadata) = checked_source_metadata(path)?;
    if metadata.is_symlink() {
        fs::canonicalize(&path).map_err(|e| io_error("链接目标不可用", &path, e))
    } else {
        Ok(path)
    }
}

pub fn video_preview_path(path: &str) -> Result<String> {
    let path = resolved_source(path)?;
    let extension = extension(&path);
    if !matches!(
        extension.as_str(),
        "mp4" | "m4v" | "mov" | "mkv" | "avi" | "webm" | "mpeg" | "mpg" | "ogv"
    ) {
        return Err("此文件格式不支持视频预览".into());
    }
    let metadata = fs::metadata(&path).map_err(|e| io_error("无法读取视频", &path, e))?;
    if !metadata.is_file() {
        return Err("只能预览普通视频文件".into());
    }
    let resolved = fs::canonicalize(&path).map_err(|e| io_error("无法访问视频", &path, e))?;
    Ok(display(&resolved))
}

pub fn read_preview_file(path: &str, kind: &str) -> Result<Vec<u8>> {
    let path = resolved_source(path)?;
    let limit = match kind {
        "text" => 2 * 1024 * 1024,
        "pdf" => {
            if !path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
            {
                return Err("此文件不是 PDF".into());
            }
            64 * 1024 * 1024
        }
        _ => return Err("不支持的预览类型".into()),
    };
    let metadata = fs::metadata(&path).map_err(|e| io_error("无法读取文件", &path, e))?;
    if !metadata.is_file() {
        return Err("只能预览普通文件".into());
    }
    if metadata.len() > limit {
        return Err(format!(
            "文件超过预览大小限制（{} MB），请使用默认应用打开",
            limit / 1024 / 1024
        ));
    }
    let file = fs::File::open(&path).map_err(|e| io_error("无法读取文件", &path, e))?;
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| io_error("无法读取文件", &path, e))?;
    if bytes.len() as u64 > limit {
        return Err("文件超过预览大小限制，请使用默认应用打开".into());
    }
    Ok(bytes)
}

const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;

pub fn read_image(path: &str) -> Result<Vec<u8>> {
    let path = resolved_source(path)?;
    let metadata = fs::metadata(&path).map_err(|e| io_error("无法读取图片", &path, e))?;
    if !metadata.is_file() {
        return Err("只能预览普通图片文件".into());
    }
    let extension = extension(&path);
    if !matches!(
        extension.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "avif" | "heic" | "bmp"
    ) {
        return Err("此文件格式不支持图片预览".into());
    }
    if metadata.len() > MAX_IMAGE_BYTES {
        return Err("图片超过 32 MB，请使用默认应用打开".into());
    }
    let file = fs::File::open(&path).map_err(|e| io_error("无法读取图片", &path, e))?;
    let mut bytes = Vec::new();
    // Limit the read as well, in case another process grows the file after metadata().
    file.take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| io_error("无法读取图片", &path, e))?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err("图片超过 32 MB，请使用默认应用打开".into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[cfg(target_os = "macos")]
    #[test]
    fn identifies_application_bundles_in_directory_entries() {
        let dir = tempdir().unwrap();
        let app = dir.path().join("测试 应用.APP");
        fs::create_dir_all(app.join("Contents")).unwrap();
        fs::write(app.join("Contents/Info.plist"), b"").unwrap();
        let folder = dir.path().join("ordinary.app");
        fs::create_dir(&folder).unwrap();
        fs::write(dir.path().join("file.app"), b"").unwrap();

        let path = display(dir.path());
        let listing = read_directory(&path).unwrap();
        let names = listing
            .entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
        let details = read_entry_details(&path, names).unwrap();
        let basic = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| directory_entry_basic(&entry.unwrap()))
            .collect::<Vec<_>>();
        for entries in [listing.entries, details, basic] {
            let applications: Vec<_> = entries.iter().filter(|entry| entry.is_app).collect();
            assert_eq!(applications.len(), 1);
            assert_eq!(applications[0].name, "测试 应用.APP");
            assert!(applications[0].is_dir);
        }
    }
    #[test]
    fn permanently_deletes_files_and_directories_after_validating_all_paths() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("file");
        let folder = dir.path().join("folder");
        fs::write(&file, "data").unwrap();
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("nested"), "data").unwrap();
        assert!(
            delete_entries(vec![display(&file), display(&dir.path().join("missing"))]).is_err()
        );
        assert!(file.exists());
        assert!(delete_entries(vec!["/".into()]).is_err());
        delete_entries(vec![display(&file), display(&folder)]).unwrap();
        assert!(!file.exists());
        assert!(!folder.exists());
    }

    #[cfg(unix)]
    #[test]
    fn permanently_deleting_a_symlink_preserves_its_target() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("target");
        let link = dir.path().join("link");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("file"), "data").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        delete_entries(vec![display(&link)]).unwrap();
        assert!(target.join("file").exists());
        assert!(fs::symlink_metadata(link).is_err());
    }

    #[test]
    fn video_preview_checks_type_and_resolves_regular_files() {
        let dir = tempdir().unwrap();
        let video = dir.path().join("封面.MP4");
        fs::write(&video, "video").unwrap();
        assert_eq!(
            video_preview_path(&display(&video)).unwrap(),
            display(&fs::canonicalize(&video).unwrap())
        );
        let text = dir.path().join("file.txt");
        fs::write(&text, "not a video").unwrap();
        assert!(video_preview_path(&display(&text)).is_err());
        let folder = dir.path().join("folder.mp4");
        fs::create_dir(&folder).unwrap();
        assert!(video_preview_path(&display(&folder)).is_err());
        assert!(video_preview_path("relative.mp4").is_err());
    }

    #[test]
    fn preview_reads_regular_files_with_size_and_type_limits() {
        let dir = tempdir().unwrap();
        let text = dir.path().join("文本.txt");
        fs::write(&text, "你好").unwrap();
        assert_eq!(
            read_preview_file(&display(&text), "text").unwrap(),
            "你好".as_bytes()
        );
        assert!(read_preview_file(&display(&text), "pdf").is_err());
        assert!(read_preview_file(&display(dir.path()), "text").is_err());
        assert!(read_preview_file("relative", "text").is_err());
        let pdf = dir.path().join("sample.PDF");
        fs::write(&pdf, b"%PDF").unwrap();
        assert_eq!(read_preview_file(&display(&pdf), "pdf").unwrap(), b"%PDF");
        fs::File::create(&text)
            .unwrap()
            .set_len(2 * 1024 * 1024 + 1)
            .unwrap();
        assert!(read_preview_file(&display(&text), "text")
            .unwrap_err()
            .contains("限制"));
        assert!(read_preview_file(&display(&pdf), "unknown").is_err());
    }

    #[test]
    fn reads_image_bytes_and_rejects_unsupported_or_missing_files() {
        let dir = tempdir().unwrap();
        let image = dir.path().join("图片 #1.PNG");
        let bytes = b"\x89PNG\r\n\x1a\n";
        fs::write(&image, bytes).unwrap();
        assert_eq!(read_image(&display(&image)).unwrap(), bytes);
        let text = dir.path().join("notes.txt");
        fs::write(&text, "notes").unwrap();
        assert!(read_image(&display(&text)).unwrap_err().contains("格式"));
        assert!(read_image(&display(&dir.path().join("missing.png"))).is_err());
        fs::create_dir(dir.path().join("folder.png")).unwrap();
        assert!(read_image(&display(&dir.path().join("folder.png")))
            .unwrap_err()
            .contains("普通"));
        assert!(read_image("relative.png").is_err());
    }

    #[test]
    fn rejects_oversized_images_before_reading_contents() {
        let dir = tempdir().unwrap();
        let image = dir.path().join("large.png");
        fs::File::create(&image)
            .unwrap()
            .set_len(MAX_IMAGE_BYTES + 1)
            .unwrap();
        assert!(read_image(&display(&image)).unwrap_err().contains("32 MB"));
    }

    #[cfg(unix)]
    #[test]
    fn previews_image_symlinks_and_rejects_special_files() {
        use std::os::unix::fs::symlink;
        let dir = tempdir().unwrap();
        let source = dir.path().join("original.svg");
        let link = dir.path().join("linked");
        fs::write(&source, "<svg/>").unwrap();
        symlink(&source, &link).unwrap();
        assert_eq!(read_image(&display(&link)).unwrap(), b"<svg/>");
        let device = dir.path().join("device.png");
        symlink("/dev/null", &device).unwrap();
        assert!(read_image(&display(&device)).unwrap_err().contains("普通"));
    }

    #[test]
    fn reads_real_entries_and_parent() {
        let dir = tempdir().unwrap();
        fs::create_dir(dir.path().join("folder")).unwrap();
        fs::write(dir.path().join(".hidden"), "hello").unwrap();
        let listing = read_directory(&display(dir.path())).unwrap();
        assert_eq!(listing.entries.len(), 2);
        assert!(listing.parent.is_some());
        let hidden = listing
            .entries
            .iter()
            .find(|e| e.name == ".hidden")
            .unwrap();
        assert!(hidden.hidden);
        assert_eq!(hidden.size, 5);
        assert!(listing
            .entries
            .iter()
            .any(|e| e.name == "folder" && e.is_dir));
        assert!(read_directory(&display(&dir.path().join(".hidden"))).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires PUDDING_TEST_SMB_DIRECTORY to point to an accessible SMB directory"]
    fn reads_smb_directory_without_waiting_for_all_metadata() {
        let path =
            std::env::var("PUDDING_TEST_SMB_DIRECTORY").expect("set PUDDING_TEST_SMB_DIRECTORY");
        let start = std::time::Instant::now();
        let listing = read_directory(&path).unwrap();
        eprintln!(
            "SMB entries: {}, pending: {}, elapsed: {:?}",
            listing.entries.len(),
            listing
                .entries
                .iter()
                .filter(|entry| entry.metadata_pending)
                .count(),
            start.elapsed()
        );
        assert!(
            listing.entries.len() >= 128
                && listing.entries.iter().any(|entry| entry.metadata_pending)
        );
        let names: std::collections::HashSet<_> =
            listing.entries.iter().map(|entry| &entry.name).collect();
        assert_eq!(names.len(), listing.entries.len());
        let sample: Vec<_> = listing
            .entries
            .iter()
            .filter(|entry| entry.metadata_pending)
            .take(8)
            .map(|entry| entry.name.clone())
            .collect();
        let details = read_entry_details(&listing.path, sample).unwrap();
        assert!(details.iter().all(|entry| !entry.metadata_pending));
    }

    #[test]
    fn large_directory_preserves_entries_and_metadata() {
        let dir = tempdir().unwrap();
        for index in 0..160 {
            fs::write(dir.path().join(format!("item-{index:03}.txt")), b"test").unwrap();
        }
        fs::create_dir(dir.path().join("nested")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("missing", dir.path().join("broken-link")).unwrap();
        let listing = read_directory(&display(dir.path())).unwrap();
        assert_eq!(listing.entries.len(), if cfg!(unix) { 162 } else { 161 });
        assert_eq!(listing.skipped, 0);
        assert!(listing
            .entries
            .iter()
            .any(|entry| entry.name == "item-070.txt" && entry.size == 4 && !entry.is_dir));
        assert!(listing
            .entries
            .iter()
            .any(|entry| entry.name == "nested" && entry.is_dir));
        #[cfg(unix)]
        assert!(listing
            .entries
            .iter()
            .any(|entry| entry.name == "broken-link" && entry.is_symlink));
    }

    #[test]
    fn rejects_traversal_and_portability_hazards() {
        for name in [
            "",
            " ",
            ".",
            "..",
            "../outside",
            "a/b",
            "a\\b",
            "CON.txt",
            "LPT1",
            "name.",
            "name ",
            "bad\0name",
        ] {
            assert!(validate_name(name).is_err(), "accepted {name:?}");
        }
        assert!(validate_name("设计资料 2026").is_ok());
    }

    #[test]
    fn create_file_is_empty_validated_and_never_overwrites() {
        let dir = tempdir().unwrap();
        let parent = display(dir.path());
        let path = create_file(&parent, "新建 文件.txt").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"");
        fs::write(&path, b"keep").unwrap();
        assert!(create_file(&parent, "新建 文件.txt")
            .unwrap_err()
            .contains("同名"));
        assert_eq!(fs::read(&path).unwrap(), b"keep");
        fs::create_dir(dir.path().join("folder")).unwrap();
        assert!(create_file(&parent, "folder").is_err());
        assert!(create_file(&parent, "../outside").is_err());
        assert!(create_file(&parent, "CON.txt").is_err());
        assert!(create_file(&parent, "no-extension").is_ok());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("missing", dir.path().join("broken")).unwrap();
            assert!(create_file(&parent, "broken").is_err());
            assert!(fs::symlink_metadata(dir.path().join("broken"))
                .unwrap()
                .is_symlink());
        }
    }

    #[test]
    fn create_and_rename_never_intentionally_overwrite() {
        let dir = tempdir().unwrap();
        let parent = display(dir.path());
        let path = create_folder(&parent, "one").unwrap();
        assert!(create_folder(&parent, "one").is_err());
        create_folder(&parent, "two").unwrap();
        assert!(rename_entry(&path, "two").is_err());
        let renamed = rename_entry(&path, "three").unwrap();
        assert!(Path::new(&renamed).is_dir());
        assert!(!Path::new(&path).exists());
    }

    #[test]
    fn transfer_progress_counts_nested_bytes_and_moved_items() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(source.join("nested/file"), vec![42; 300_000]).unwrap();
        let mut progress = Vec::new();
        transfer_entries_with_progress(
            vec![display(&source)],
            &display(&target),
            "copy",
            "reject",
            vec![],
            |done, total| progress.push((done, total)),
        )
        .unwrap();
        assert_eq!(progress.first(), Some(&(0, Some(300_000))));
        assert_eq!(progress.last(), Some(&(300_000, Some(300_000))));
        assert_eq!(
            fs::read(target.join("source/nested/file")).unwrap().len(),
            300_000
        );
        let moved = dir.path().join("moved");
        fs::create_dir(&moved).unwrap();
        progress.clear();
        transfer_entries_with_progress(
            vec![display(&source)],
            &display(&moved),
            "cut",
            "reject",
            vec![],
            |done, total| progress.push((done, total)),
        )
        .unwrap();
        assert_eq!(progress.first(), Some(&(0, Some(1))));
        assert_eq!(progress.last(), Some(&(1, Some(1))));
    }

    #[test]
    fn recursive_copy_checks_conflicts_and_descendants() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(source.join("nested/file.txt"), "keep me").unwrap();
        let paths = vec![display(&source)];
        assert!(transfer_entries(paths.clone(), &display(&source.join("nested")), "copy").is_err());
        transfer_entries(paths.clone(), &display(&target), "copy").unwrap();
        assert_eq!(
            fs::read_to_string(target.join("source/nested/file.txt")).unwrap(),
            "keep me"
        );
        assert!(source.join("nested/file.txt").exists());
        assert!(transfer_entries(paths, &display(&target), "copy").is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn recognizes_gvfs_mounts_without_chmod_support() {
        let root = Path::new("/run/user/1000/gvfs");
        assert!(is_gvfs_no_chmod_path(
            Path::new("/run/user/1000/gvfs/smb-share:server=host,share=files/folder/file"),
            root
        ));
        assert!(!is_gvfs_no_chmod_path(
            Path::new("/run/user/1000/gvfs/sftp:host=host/file"),
            root
        ));
        assert!(is_gvfs_no_chmod_path(
            Path::new("/run/user/1000/gvfs/mtp:host=%5Busb%3A001%2C002%5D/file"),
            root
        ));
        assert!(!is_gvfs_no_chmod_path(
            Path::new("/run/user/1000/gvfs-other/smb-share:server=host/file"),
            root
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires PUDDING_TEST_SMB_DIRECTORY to point to a readable CIFS/SMB mount"]
    fn recognizes_cifs_mount() {
        let destination = PathBuf::from(std::env::var_os("PUDDING_TEST_SMB_DIRECTORY").unwrap());
        assert!(is_cifs_mount(&destination));
        assert!(!preserve_copy_permissions(&destination));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires PUDDING_TEST_SMB_DIRECTORY to point to a writable SMB directory"]
    fn copies_file_to_smb() {
        let destination = PathBuf::from(std::env::var_os("PUDDING_TEST_SMB_DIRECTORY").unwrap());
        assert!(!preserve_copy_permissions(&destination));
        let source = tempfile::tempdir().unwrap();
        let name = format!("pudding-upload-test-{}", std::process::id());
        let input = source.path().join(&name);
        let output = destination.join(&name);
        fs::write(&input, b"SMB upload test").unwrap();
        copy_entry(&input, &output, &mut |_| {}).unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"SMB upload test");
        fs::remove_file(output).unwrap();
    }

    #[test]
    fn conflicts_can_keep_both_or_replace_files_and_directories() {
        let root = tempdir().unwrap();
        let source = root.path().join("source");
        let dest = root.path().join("dest");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&dest).unwrap();
        let source = source.canonicalize().unwrap();
        let dest = dest.canonicalize().unwrap();
        fs::write(source.join("报告.txt"), "new").unwrap();
        fs::write(dest.join("报告.txt"), "old").unwrap();
        fs::write(dest.join("报告 副本.txt"), "other").unwrap();
        let paths = vec![display(&source.join("报告.txt"))];
        let conflicts = transfer_conflicts(paths.clone(), &display(&dest)).unwrap();
        assert_eq!(conflicts, vec![display(&dest.join("报告.txt"))]);
        let copied = transfer_entries_with_policy(
            paths.clone(),
            &display(&dest),
            "copy",
            "keep",
            conflicts.clone(),
        )
        .unwrap();
        assert_eq!(copied, vec![display(&dest.join("报告 副本 2.txt"))]);
        assert_eq!(fs::read_to_string(dest.join("报告.txt")).unwrap(), "old");
        assert!(transfer_entries_with_policy(
            paths.clone(),
            &display(&dest),
            "copy",
            "replace",
            vec![]
        )
        .is_err());
        transfer_entries_with_policy(paths, &display(&dest), "cut", "replace", conflicts).unwrap();
        assert_eq!(fs::read_to_string(dest.join("报告.txt")).unwrap(), "new");
        assert!(!source.join("报告.txt").exists());
        fs::create_dir(source.join("folder")).unwrap();
        fs::write(source.join("folder/new"), "new").unwrap();
        fs::create_dir(dest.join("folder")).unwrap();
        fs::write(dest.join("folder/old"), "old").unwrap();
        let paths = vec![display(&source.join("folder"))];
        transfer_entries_with_policy(
            paths,
            &display(&dest),
            "copy",
            "replace",
            vec![display(&dest.join("folder"))],
        )
        .unwrap();
        assert!(dest.join("folder/new").exists());
        assert!(!dest.join("folder/old").exists());
    }

    #[cfg(unix)]
    #[test]
    fn failed_replacement_restores_original_and_same_folder_can_keep_both() {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        let root = tempdir().unwrap();
        let source = root.path().join("source");
        let dest = root.path().join("dest");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&dest).unwrap();
        let source = source.canonicalize().unwrap();
        let dest = dest.canonicalize().unwrap();
        let fifo = source.join("fifo");
        let fifo_path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: fifo_path is NUL-terminated and lives through the call.
        assert_eq!(unsafe { libc::mkfifo(fifo_path.as_ptr(), 0o600) }, 0);
        fs::write(dest.join("fifo"), "original").unwrap();
        let paths = vec![display(&fifo)];
        assert!(transfer_entries_with_policy(
            paths,
            &display(&dest),
            "copy",
            "replace",
            vec![display(&dest.join("fifo"))]
        )
        .is_err());
        assert_eq!(fs::read_to_string(dest.join("fifo")).unwrap(), "original");
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);
        fs::write(source.join("file.txt"), "content").unwrap();
        let paths = vec![display(&source.join("file.txt"))];
        assert!(transfer_entries_with_policy(
            paths.clone(),
            &display(&source),
            "copy",
            "replace",
            vec![display(&source.join("file.txt"))]
        )
        .is_err());
        transfer_entries_with_policy(paths, &display(&source), "copy", "keep", vec![]).unwrap();
        assert_eq!(
            fs::read_to_string(source.join("file 副本.txt")).unwrap(),
            "content"
        );
    }

    #[test]
    fn move_and_invalid_modes() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("file.txt");
        let target = dir.path().join("target");
        fs::write(&source, "content").unwrap();
        fs::create_dir(&target).unwrap();
        assert!(transfer_entries(vec![display(&source)], &display(&target), "invalid").is_err());
        transfer_entries(vec![display(&source)], &display(&target), "cut").unwrap();
        assert!(!source.exists());
        assert_eq!(
            fs::read_to_string(target.join("file.txt")).unwrap(),
            "content"
        );
    }

    #[cfg(unix)]
    #[test]
    fn copies_file_directory_and_unavailable_symlinks_without_following_them() {
        use std::os::unix::fs::symlink;
        let dir = tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(source.join("video.mp4"), "video").unwrap();
        fs::write(source.join("report.pdf"), "%PDF").unwrap();
        symlink("video.mp4", source.join("video-link")).unwrap();
        symlink("report.pdf", source.join("report-link")).unwrap();
        symlink("missing", source.join("broken")).unwrap();
        symlink(".", source.join("cycle")).unwrap();
        symlink(&source, source.join("absolute")).unwrap();
        let listing = read_directory(&display(&source)).unwrap();
        let link = listing
            .entries
            .iter()
            .find(|e| e.name == "video-link")
            .unwrap();
        assert!(link.is_symlink && !link.is_dir && !link.link_unavailable);
        assert_eq!(link.link_target.as_deref(), Some("video.mp4"));
        assert_eq!(link.extension, "mp4");
        assert!(listing
            .entries
            .iter()
            .any(|e| e.name == "cycle" && e.is_symlink && e.is_dir));
        assert!(listing
            .entries
            .iter()
            .any(|e| e.name == "broken" && e.is_symlink && e.link_unavailable));
        assert_eq!(
            video_preview_path(&link.path).unwrap(),
            display(&source.join("video.mp4").canonicalize().unwrap())
        );
        assert_eq!(
            read_preview_file(&display(&source.join("report-link")), "pdf").unwrap(),
            b"%PDF"
        );
        assert!(resolved_source(&display(&source.join("broken")))
            .unwrap_err()
            .contains("链接目标不可用"));

        transfer_entries(vec![display(&source)], &display(&target), "copy").unwrap();
        let copy = target.join("source");
        for name in ["video-link", "report-link", "broken", "cycle", "absolute"] {
            assert_eq!(
                fs::read_link(copy.join(name)).unwrap(),
                fs::read_link(source.join(name)).unwrap()
            );
        }
        assert_eq!(
            fs::read_to_string(copy.join("video-link")).unwrap(),
            "video"
        );
        assert!(fs::symlink_metadata(source.join("broken"))
            .unwrap()
            .is_symlink());

        let conflicting = target.join("broken");
        fs::write(&conflicting, "old").unwrap();
        transfer_entries_with_policy(
            vec![display(&source.join("broken"))],
            &display(&target),
            "copy",
            "replace",
            vec![display(&conflicting.canonicalize().unwrap())],
        )
        .unwrap();
        assert_eq!(fs::read_link(conflicting).unwrap(), Path::new("missing"));
    }
}

#[cfg(test)]
mod directory_size_tests {
    use super::*;

    #[test]
    fn counts_nested_files_without_following_links() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("nested")).unwrap();
        fs::write(root.path().join("a"), b"123").unwrap();
        fs::write(root.path().join("nested/b"), b"12345").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.path(), root.path().join("nested/link")).unwrap();
        assert_eq!(directory_size(root.path().to_str().unwrap()).unwrap(), 8);
    }
}
