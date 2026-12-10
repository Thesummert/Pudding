use super::Options;
use gtk::gio;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    ffi::{CString, OsStr, OsString},
    fs,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};
use url::Url;
use zbus::zvariant::{OwnedValue, Value};

type Filter = (String, Vec<(u32, String)>);
type Choice = (String, String, Vec<(String, String)>, String);

fn option<T>(options: &Options, key: &str) -> Option<T>
where
    T: TryFrom<OwnedValue>,
{
    T::try_from(options.get(key)?.try_clone().ok()?).ok()
}

fn from_bytes(mut bytes: Vec<u8>) -> PathBuf {
    if bytes.last() == Some(&0) {
        bytes.pop();
    }
    OsString::from_vec(bytes).into()
}

fn uri(path: &Path) -> Result<String, String> {
    Url::from_file_path(path)
        .map(String::from)
        .map_err(|()| "无法转换本地路径".into())
}

fn local_path(location: &str) -> Result<PathBuf, String> {
    let path = Path::new(location);
    if path.is_absolute() {
        return Ok(path.to_owned());
    }
    Url::parse(location)
        .ok()
        .as_ref()
        .and_then(crate::open_requests::local_url)
        .ok_or_else(|| "请输入绝对路径或本地文件地址".into())
}

fn name_only(path: &Path) -> bool {
    matches!(path.components().next(), Some(Component::Normal(name)) if name == path.as_os_str())
        && !path.as_os_str().as_bytes().contains(&0)
}

fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Mode {
    Files,
    Folders,
    SaveFile,
    SaveFiles,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Chooser {
    pub title: String,
    app_id: String,
    accept_label: String,
    mode: Mode,
    multiple: bool,
    #[serde(skip)]
    pub modal: bool,
    initial_location: String,
    initial_name: String,
    initial_filter: Option<usize>,
    filter_names: Vec<String>,
    choices: Vec<Choice>,
    places: Vec<(String, String)>,
    #[serde(skip)]
    filters: Vec<Filter>,
    #[serde(skip)]
    save_names: Vec<PathBuf>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    name: String,
    location: String,
    is_dir: bool,
    size: Option<u64>,
    modified: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    location: String,
    display_path: String,
    parent: Option<String>,
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    location: String,
    selected: Vec<String>,
    filename: String,
    filter: Option<usize>,
    choices: Vec<String>,
    replace: bool,
    read_only: bool,
}

impl Chooser {
    fn new(mode: Mode, app_id: &str, title: &str, options: &Options) -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let current_file: Option<PathBuf> = (mode == Mode::SaveFile)
            .then(|| option(options, "current_file").map(from_bytes))
            .flatten()
            .filter(|path| path.is_absolute());
        let current_folder = option(options, "current_folder").map(from_bytes);
        let folder = current_file
            .as_deref()
            .and_then(Path::parent)
            .or(current_folder.as_deref())
            .filter(|path| path.is_absolute())
            .unwrap_or(&home);
        let initial_name = current_file
            .as_ref()
            .map(|path| name(path))
            .or_else(|| option(options, "current_name"))
            .unwrap_or_default();

        let mut filters: Vec<Filter> = option(options, "filters").unwrap_or_default();
        let initial_filter = option::<Filter>(options, "current_filter")
            .map(|current| {
                filters
                    .iter()
                    .position(|filter| filter == &current)
                    .unwrap_or_else(|| {
                        filters.push(current);
                        filters.len() - 1
                    })
            })
            .or_else(|| (!filters.is_empty()).then_some(0));
        let filter_names = filters.iter().map(|(title, _)| title.clone()).collect();
        let mut seen = HashSet::new();
        let places = [
            ("主文件夹", Some(home.clone())),
            ("桌面", dirs::desktop_dir()),
            ("文档", dirs::document_dir()),
            ("下载", dirs::download_dir()),
            ("图片", dirs::picture_dir()),
            ("根目录", Some(PathBuf::from("/"))),
        ]
        .into_iter()
        .filter_map(|(label, path)| {
            let path = path?;
            if !path.is_dir() || !seen.insert(path.clone()) {
                return None;
            }
            Some((label.into(), uri(&path).ok()?))
        })
        .collect();

        let default_title = match mode {
            Mode::Files => "打开文件",
            Mode::Folders => "选择文件夹",
            Mode::SaveFile => "保存文件",
            Mode::SaveFiles => "选择保存位置",
        };
        let default_accept = match mode {
            Mode::Files => "打开",
            Mode::Folders => "选择",
            Mode::SaveFile | Mode::SaveFiles => "保存",
        };
        let accept_label = option::<String>(options, "accept_label")
            .filter(|label| !label.is_empty())
            .map(|label| label.replace('_', ""))
            .unwrap_or_else(|| default_accept.into());

        Self {
            title: if title.is_empty() {
                default_title.into()
            } else {
                title.into()
            },
            app_id: app_id.into(),
            accept_label,
            mode,
            multiple: matches!(mode, Mode::Files | Mode::Folders)
                && option(options, "multiple").unwrap_or(false),
            modal: option(options, "modal").unwrap_or(true),
            initial_location: uri(folder)
                .or_else(|_| uri(&home))
                .unwrap_or_else(|_| "file:///".into()),
            initial_name,
            initial_filter,
            filter_names,
            choices: option(options, "choices").unwrap_or_default(),
            places,
            filters,
            save_names: Vec::new(),
        }
    }

    pub fn open(app_id: &str, title: &str, options: &Options) -> Self {
        let mode = if option(options, "directory").unwrap_or(false) {
            Mode::Folders
        } else {
            Mode::Files
        };
        Self::new(mode, app_id, title, options)
    }

    pub fn save(app_id: &str, title: &str, options: &Options) -> Self {
        Self::new(Mode::SaveFile, app_id, title, options)
    }

    pub fn save_many(app_id: &str, title: &str, options: &Options) -> Result<Self, ()> {
        let mut chooser = Self::new(Mode::SaveFiles, app_id, title, options);
        chooser.save_names = option::<Vec<Vec<u8>>>(options, "files")
            .unwrap_or_default()
            .into_iter()
            .map(from_bytes)
            .collect();
        if chooser.save_names.is_empty() || !chooser.save_names.iter().all(|path| name_only(path)) {
            return Err(());
        }
        Ok(chooser)
    }

    fn filter(&self, index: Option<usize>) -> Result<Option<&Filter>, String> {
        index
            .map(|index| {
                self.filters
                    .get(index)
                    .ok_or_else(|| "文件筛选条件无效".into())
            })
            .transpose()
    }

    pub fn list(
        &self,
        location: &str,
        index: Option<usize>,
        hidden: bool,
    ) -> Result<Listing, String> {
        let path = local_path(location)?;
        // Canonicalize only typed paths so browsing through a symlink preserves its name and parent.
        let path = if location.starts_with('/') {
            path.canonicalize()
                .map_err(|error| format!("无法打开文件夹：{error}"))?
        } else {
            path
        };
        let filter = self.filter(index)?;
        let entries = fs::read_dir(&path).map_err(|error| format!("无法打开文件夹：{error}"))?;
        let mut entries: Vec<_> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                if !hidden && entry.file_name().as_bytes().starts_with(b".") {
                    return None;
                }
                let path = entry.path();
                let kind = entry.file_type().ok()?;
                let is_dir = kind.is_dir() || (kind.is_symlink() && path.is_dir());
                if !is_dir
                    && (matches!(self.mode, Mode::Folders | Mode::SaveFiles)
                        || !(kind.is_file() || (kind.is_symlink() && path.is_file()))
                        || !matches_filter(&path, filter))
                {
                    return None;
                }
                let metadata = fs::metadata(&path).ok();
                Some(Entry {
                    name: name(&path),
                    location: uri(&path).ok()?,
                    is_dir,
                    size: metadata.as_ref().map(|value| value.len()),
                    modified: metadata
                        .and_then(|value| value.modified().ok())
                        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
                        .map(|value| value.as_secs()),
                })
            })
            .collect();
        entries.sort_by_cached_key(|entry| (!entry.is_dir, entry.name.to_lowercase()));
        Ok(Listing {
            location: uri(&path)?,
            display_path: path.to_string_lossy().into_owned(),
            parent: path.parent().map(uri).transpose()?,
            entries,
        })
    }

    pub fn confirm(&self, selection: Selection) -> Result<Result<Options, String>, String> {
        let folder = local_path(&selection.location)?;
        if !folder.is_dir() {
            return Err("选择的文件夹已不可用".into());
        }
        let filter = self.filter(selection.filter)?;
        let paths = match self.mode {
            Mode::Files | Mode::Folders => {
                let mut paths = selection
                    .selected
                    .iter()
                    .map(|path| local_path(path))
                    .collect::<Result<Vec<_>, _>>()?;
                paths.retain(|path| match self.mode {
                    Mode::Files => path.is_file() && matches_filter(path, filter),
                    _ => path.is_dir(),
                });
                if paths.len() != selection.selected.len() {
                    return Err("有选中的项目已不可用或不符合筛选条件".into());
                }
                if self.mode == Mode::Folders && paths.is_empty() {
                    paths.push(folder);
                }
                if paths.is_empty() || (!self.multiple && paths.len() != 1) {
                    return Err("请选择符合要求的项目".into());
                }
                paths
            }
            Mode::SaveFile => {
                let filename = Path::new(&selection.filename);
                if !name_only(filename) {
                    return Err("请输入有效的文件名".into());
                }
                let path = folder.join(filename);
                if exists(&path)? {
                    if !path.is_file() {
                        return Err("已有同名项目，请使用其他文件名".into());
                    }
                    if !selection.replace {
                        return Ok(Err(selection.filename));
                    }
                }
                vec![path]
            }
            Mode::SaveFiles => unique_paths(&folder, &self.save_names)?,
        };

        let uris = paths
            .iter()
            .map(|path| uri(path))
            .collect::<Result<Vec<_>, _>>()?;
        let choices: Vec<_> = self
            .choices
            .iter()
            .zip(selection.choices)
            .filter(|((_, _, options, _), value)| {
                if options.is_empty() {
                    value == "true" || value == "false"
                } else {
                    options.iter().any(|(id, _)| id == value)
                }
            })
            .map(|((id, _, _, _), value)| (id.clone(), value))
            .collect();
        let mut results = Options::new();
        results.insert("uris".into(), owned(uris)?);
        if matches!(self.mode, Mode::Files | Mode::Folders) {
            results.insert("writable".into(), OwnedValue::from(!selection.read_only));
        }
        if !choices.is_empty() {
            results.insert("choices".into(), owned(choices)?);
        }
        if let Some(filter) = filter {
            results.insert("current_filter".into(), owned(filter.clone())?);
        }
        Ok(Ok(results))
    }
}

fn owned<'a>(value: impl Into<Value<'a>>) -> Result<OwnedValue, String> {
    OwnedValue::try_from(value.into()).map_err(|error| error.to_string())
}

fn matches_filter(path: &Path, filter: Option<&Filter>) -> bool {
    let Some((_, rules)) = filter else {
        return true;
    };
    let mut content_type = None;
    rules.iter().any(|(kind, rule)| match kind {
        0 => {
            let glob = CString::new(rule.as_str());
            let filename = CString::new(path.file_name().unwrap_or_default().as_bytes());
            matches!((glob, filename), (Ok(glob), Ok(filename)) if
                unsafe { libc::fnmatch(glob.as_ptr(), filename.as_ptr(), 0) } == 0)
        }
        1 => {
            let content_type =
                content_type.get_or_insert_with(|| gio::content_type_guess(Some(path), &[]).0);
            if let Some(prefix) = rule.strip_suffix('*') {
                gio::content_type_get_mime_type(content_type)
                    .is_some_and(|mime| mime.starts_with(prefix))
            } else {
                gio::content_type_from_mime_type(rule)
                    .is_some_and(|expected| gio::content_type_is_a(content_type, &expected))
            }
        }
        _ => false,
    })
}

fn exists(path: &Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("无法检查保存位置：{error}")),
    }
}

fn unique_paths(folder: &Path, names: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut used = HashSet::new();
    let mut paths = Vec::with_capacity(names.len());
    for name in names {
        let mut path = folder.join(name);
        let mut suffix = 2;
        while used.contains(&path) || exists(&path)? {
            let mut candidate = name
                .file_stem()
                .map(OsStr::to_os_string)
                .unwrap_or_default();
            candidate.push(format!(" ({suffix})"));
            if let Some(extension) = name.extension() {
                candidate.push(".");
                candidate.push(extension);
            }
            path = folder.join(candidate);
            suffix += 1;
        }
        used.insert(path.clone());
        paths.push(path);
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(folder: &Path) -> Selection {
        Selection {
            location: uri(folder).unwrap(),
            selected: Vec::new(),
            filename: String::new(),
            filter: None,
            choices: Vec::new(),
            replace: false,
            read_only: false,
        }
    }

    #[test]
    fn opens_filtered_files_without_losing_non_utf8_names() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path();
        let raw_name = OsStr::from_bytes(b"name-\xff.txt");
        let text = folder.join(raw_name);
        let image = folder.join("photo.png");
        fs::write(&text, b"hello").unwrap();
        fs::write(&image, []).unwrap();
        let mut options = Options::new();
        options.insert(
            "filters".into(),
            owned(vec![("Text".to_owned(), vec![(0u32, "*.txt".to_owned())])]).unwrap(),
        );
        options.insert("multiple".into(), OwnedValue::from(true));
        let chooser = Chooser::open("", "", &options);
        let mut selection = selection(folder);
        selection.filter = chooser.initial_filter;
        let listing = chooser
            .list(&selection.location, selection.filter, false)
            .unwrap();
        assert_eq!(listing.entries.len(), 1);
        selection.selected.push(uri(&text).unwrap());
        let results = chooser.confirm(selection).unwrap().unwrap();
        let uris: Vec<String> = option(&results, "uris").unwrap();
        assert_eq!(local_path(&uris[0]).unwrap(), text);
    }

    #[test]
    fn save_rejects_non_names_and_bulk_save_avoids_collisions() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path();
        fs::write(folder.join("report.txt"), b"original").unwrap();
        let mut options = Options::new();
        options.insert(
            "files".into(),
            owned(vec![b"../report.txt\0".to_vec()]).unwrap(),
        );
        assert!(Chooser::save_many("", "", &options).is_err());

        options.insert(
            "files".into(),
            owned(vec![b"report.txt\0".to_vec(), b"report.txt\0".to_vec()]).unwrap(),
        );
        let results = Chooser::save_many("", "", &options)
            .unwrap()
            .confirm(selection(folder))
            .unwrap()
            .unwrap();
        let uris: Vec<String> = option(&results, "uris").unwrap();
        assert_eq!(
            uris,
            [
                uri(&folder.join("report (2).txt")).unwrap(),
                uri(&folder.join("report (3).txt")).unwrap(),
            ]
        );
        assert_eq!(fs::read(folder.join("report.txt")).unwrap(), b"original");

        let chooser = Chooser::save("", "", &Options::new());
        let mut selection = selection(folder);
        selection.filename = "report.txt".into();
        assert_eq!(
            chooser.confirm(selection).unwrap().unwrap_err(),
            "report.txt"
        );
    }
}
