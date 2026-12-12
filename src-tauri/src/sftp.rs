use url::Url;

fn validate_address(address: &str, username: &str) -> Result<Url, String> {
    let mut url = Url::parse(address.trim())
        .map_err(|_| "请输入有效的 SFTP 地址，例如 sftp://server:22/path".to_string())?;
    if url.scheme() != "sftp"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("请输入不含账户信息、查询参数或片段的 sftp:// 服务器地址".into());
    }
    let username = username.trim();
    if username.is_empty() || username.chars().any(char::is_control) {
        return Err("请输入有效的 SSH 用户名".into());
    }
    url.set_username(username)
        .map_err(|_| "无效的 SSH 用户名")?;
    Ok(url)
}

pub fn connect(address: &str, username: &str, password: &str) -> Result<String, String> {
    let url = validate_address(address, username)?;
    #[cfg(target_os = "linux")]
    {
        linux_connect(&url, username.trim(), password)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (url, password);
        Err("当前系统暂不支持 SFTP 连接".into())
    }
}

#[cfg(target_os = "linux")]
fn linux_connect(url: &Url, username: &str, password: &str) -> Result<String, String> {
    use gio::prelude::*;
    use gtk::{gio, glib};
    use std::{cell::Cell, rc::Rc};
    let context = glib::MainContext::new();
    context
        .with_thread_default(|| {
            let file = gio::File::for_uri(url.as_str());
            let operation = gio::MountOperation::new();
            let user = username.to_owned();
            let password = password.to_owned();
            let requested = Cell::new(false);
            operation.connect_ask_password(move |op, _, _, _, _| {
                if requested.replace(true) {
                    op.reply(gio::MountOperationResult::Aborted);
                    return;
                }
                op.set_username(Some(&user));
                op.set_password(Some(&password));
                op.set_password_save(gio::PasswordSave::Never);
                op.reply(gio::MountOperationResult::Handled);
            });
            let question = Rc::new(Cell::new(false));
            let question_seen = question.clone();
            operation.connect_local("ask-question", false, move |args| {
                question_seen.set(true);
                if let Ok(op) = args[0].get::<gio::MountOperation>() {
                    op.reply(gio::MountOperationResult::Aborted);
                }
                None
            });
            let result = context.block_on(
                file.mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&operation)),
            );
            if let Err(error) = result {
                if question.get() {
                    return Err(
                        "SSH 服务器需要交互确认。请先在终端使用 ssh 连接并核验服务器指纹，再重试。"
                            .into(),
                    );
                }
                if !error.matches(gio::IOErrorEnum::AlreadyMounted) {
                    return Err(format!(
                        "无法连接 SFTP：{error}（请确认 GVfs SFTP 后端和 gvfs-fuse 已运行）"
                    ));
                }
            }
            let runtime = std::env::var_os("XDG_RUNTIME_DIR")
                .ok_or("未设置 XDG_RUNTIME_DIR，无法访问 GVfs 挂载目录")?;
            gvfs_path_in(url, username, &std::path::Path::new(&runtime).join("gvfs"))
        })
        .map_err(|e| format!("无法初始化挂载服务：{e}"))?
}

#[cfg(target_os = "linux")]
fn gvfs_path_in(url: &Url, username: &str, mount_dir: &std::path::Path) -> Result<String, String> {
    use gtk::glib;
    let decode = |s: &str| glib::uri_unescape_string(s, None::<&str>).map(|v| v.to_string());
    let host = url.host_str().ok_or("缺少服务器地址")?;
    let mut matches = Vec::new();
    for entry in std::fs::read_dir(mount_dir)
        .map_err(|e| format!("无法读取 GVfs 挂载目录：{e}；请确认 gvfs-fuse 已运行"))?
        .flatten()
    {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(fields) = name.strip_prefix("sftp:") else {
            continue;
        };
        let mut server = None;
        let mut user = None;
        let mut port = None;
        for field in fields.split(',') {
            if let Some((key, value)) = field.split_once('=') {
                match key {
                    "host" => server = decode(value),
                    "user" => user = decode(value),
                    "port" => port = value.parse::<u16>().ok(),
                    _ => {}
                }
            }
        }
        if server
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(host))
            && user.as_deref() == Some(username)
            && port.unwrap_or(22) == url.port().unwrap_or(22)
        {
            matches.push(entry.path());
        }
    }
    if matches.len() != 1 {
        return Err("无法唯一确定 SFTP 挂载路径，请检查 gvfs-fuse 或卸载重复连接".into());
    }
    let mut path = matches.pop().unwrap();
    for segment in url.path_segments().ok_or("远程路径无效")? {
        if segment.is_empty() {
            continue;
        }
        let segment = decode(segment).ok_or("远程路径编码无效")?;
        if segment == "." || segment == ".." || segment.contains('/') || segment.contains('\0') {
            return Err("远程路径无效".into());
        }
        path.push(segment);
    }
    if !path.is_dir() {
        return Err("SFTP 已连接，但指定目录不存在或无法访问".into());
    }
    Ok(path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_credentials_and_invalid_addresses() {
        assert!(validate_address("sftp://server:2222/目录", "alice").is_ok());
        for value in [
            "ssh://server",
            "sftp://user:pass@server",
            "sftp://server/?x=1",
            "sftp://server/#x",
        ] {
            assert!(validate_address(value, "alice").is_err());
        }
        assert!(validate_address("sftp://server", "").is_err());
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn resolves_matching_user_host_port_and_path() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir
            .path()
            .join("sftp:host=example.com,user=alice,port=2222");
        std::fs::create_dir_all(mount.join("some dir")).unwrap();
        let url = validate_address("sftp://example.com:2222/some%20dir", "alice").unwrap();
        assert_eq!(
            gvfs_path_in(&url, "alice", dir.path()).unwrap(),
            mount.join("some dir").to_str().unwrap()
        );
        assert!(gvfs_path_in(&url, "bob", dir.path()).is_err());
        assert!(gvfs_path_in(
            &validate_address("sftp://example.com:2222/a%2Fb", "alice").unwrap(),
            "alice",
            dir.path()
        )
        .is_err());
    }
}
