mod selection;

use self::selection::{Chooser, Listing, Selection};
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};
use tauri::{async_runtime, Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use zbus::{
    fdo::{self, DBusProxy},
    message::Header,
    names::OwnedUniqueName,
    object_server::ObjectServer,
    zvariant::{ObjectPath, OwnedValue},
};

const NAME: &str = "org.freedesktop.impl.portal.desktop.pudding";
const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
type Options = HashMap<String, OwnedValue>;
type Reply = (u32, Options);
type Sender = async_runtime::Sender<Reply>;

#[derive(Default)]
struct Windows(Mutex<HashMap<String, (Chooser, Sender)>>);

impl Windows {
    fn chooser(&self, label: &str) -> Result<Chooser, String> {
        self.0
            .lock()
            .unwrap()
            .get(label)
            .map(|(chooser, _)| chooser.clone())
            .ok_or_else(|| "文件选择请求已结束".into())
    }

    fn finish(&self, label: &str, reply: Reply) {
        if let Some((_, sender)) = self.0.lock().unwrap().remove(label) {
            let _ = sender.try_send(reply);
        }
    }
}

struct Request {
    owner: OwnedUniqueName,
    reply: Sender,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
impl Request {
    async fn close(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<()> {
        if header.sender() != Some(&*self.owner) {
            return Err(fdo::Error::AccessDenied("Invalid request owner".into()));
        }
        let _ = self.reply.try_send((2, Options::new()));
        Ok(())
    }
}

struct Portal(Arc<OnceLock<tauri::AppHandle>>);

#[zbus::interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl Portal {
    #[zbus(out_args("response", "results"))]
    async fn open_file(
        &self,
        handle: ObjectPath<'_>,
        app_id: &str,
        parent_window: &str,
        title: &str,
        options: Options,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] connection: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<Reply> {
        let owner = portal_owner(connection, &header).await?;
        self.choose(
            server,
            handle,
            owner,
            parent_window,
            Chooser::open(app_id, title, &options),
        )
        .await
    }

    #[zbus(out_args("response", "results"))]
    async fn save_file(
        &self,
        handle: ObjectPath<'_>,
        app_id: &str,
        parent_window: &str,
        title: &str,
        options: Options,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] connection: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<Reply> {
        let owner = portal_owner(connection, &header).await?;
        self.choose(
            server,
            handle,
            owner,
            parent_window,
            Chooser::save(app_id, title, &options),
        )
        .await
    }

    #[zbus(out_args("response", "results"))]
    async fn save_files(
        &self,
        handle: ObjectPath<'_>,
        app_id: &str,
        parent_window: &str,
        title: &str,
        options: Options,
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] connection: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<Reply> {
        let owner = portal_owner(connection, &header).await?;
        let Ok(chooser) = Chooser::save_many(app_id, title, &options) else {
            return Ok((2, Options::new()));
        };
        self.choose(server, handle, owner, parent_window, chooser)
            .await
    }
}

async fn portal_owner(
    connection: &zbus::Connection,
    header: &Header<'_>,
) -> fdo::Result<OwnedUniqueName> {
    let owner = DBusProxy::new(connection)
        .await?
        .get_name_owner(DESKTOP.try_into().expect("valid portal name"))
        .await?;
    if header.sender() != Some(&*owner) {
        return Err(fdo::Error::AccessDenied(
            "Use org.freedesktop.portal.FileChooser".into(),
        ));
    }
    Ok(owner)
}

impl Portal {
    async fn choose(
        &self,
        server: &ObjectServer,
        handle: ObjectPath<'_>,
        owner: OwnedUniqueName,
        parent: &str,
        chooser: Chooser,
    ) -> fdo::Result<Reply> {
        let app = self.0.clone();
        let app = async_runtime::spawn_blocking(move || app.wait().clone())
            .await
            .map_err(|error| fdo::Error::Failed(error.to_string()))?;
        let (sender, mut receiver) = async_runtime::channel(1);
        if !server
            .at(
                &handle,
                Request {
                    owner,
                    reply: sender.clone(),
                },
            )
            .await?
        {
            return Err(fdo::Error::Failed("Duplicate request handle".into()));
        }
        let label = format!(
            "chooser-{}",
            super::WINDOW_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        app.state::<Windows>()
            .0
            .lock()
            .unwrap()
            .insert(label.clone(), (chooser.clone(), sender));

        let window_app = app.clone();
        let window_label = label.clone();
        let parent = parent.to_owned();
        let create = app.run_on_main_thread(move || {
            let app = window_app;
            if app.state::<Windows>().chooser(&window_label).is_err() {
                return;
            }
            let result = WebviewWindowBuilder::new(
                &app,
                &window_label,
                WebviewUrl::App("index.html?file-chooser".into()),
            )
            .title(format!("{} · Pudding", chooser.title))
            .inner_size(780.0, 570.0)
            .min_inner_size(560.0, 430.0)
            .visible(false)
            .build()
            .map(|window| {
                show_dialog(&window, &parent, chooser.modal);
            });
            if let Err(error) = result {
                eprintln!("无法打开 Pudding 文件选择窗口：{error}");
                app.state::<Windows>()
                    .finish(&window_label, (2, Options::new()));
            }
        });
        if create.is_err() {
            app.state::<Windows>().finish(&label, (2, Options::new()));
        }

        let reply = receiver.recv().await.unwrap_or_else(|| (2, Options::new()));
        app.state::<Windows>().finish(&label, (1, Options::new()));
        let window_app = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Some(window) = window_app.get_webview_window(&label) {
                let _ = window.destroy();
            }
        });
        server.remove::<Request, _>(&handle).await?;
        Ok(reply)
    }
}

fn show_dialog(window: &WebviewWindow, parent: &str, modal: bool) {
    use gtk::{glib::translate::*, prelude::*};

    // GTK3 exposes foreign toplevels through its window-system-specific C API.
    #[link(name = "gdk-3")]
    extern "C" {
        fn gdk_wayland_window_set_transient_for_exported(
            window: *mut gtk::gdk::ffi::GdkWindow,
            parent: *const std::ffi::c_char,
        ) -> gtk::glib::ffi::gboolean;
        fn gdk_x11_window_foreign_new_for_display(
            display: *mut gtk::gdk::ffi::GdkDisplay,
            xid: std::ffi::c_ulong,
        ) -> *mut gtk::gdk::ffi::GdkWindow;
    }

    let Ok(window) = window.gtk_window() else {
        let _ = window.show();
        return;
    };
    window.set_type_hint(gtk::gdk::WindowTypeHint::Dialog);
    window.set_modal(modal && !parent.is_empty());
    window.show_all();
    window.present();
    let Some(child) = window.window() else { return };
    let display = child.display();
    match (display.type_().name(), parent.split_once(':')) {
        ("GdkWaylandDisplay", Some(("wayland", handle))) => {
            if let Ok(handle) = std::ffi::CString::new(handle) {
                unsafe {
                    gdk_wayland_window_set_transient_for_exported(child.as_ptr(), handle.as_ptr());
                }
            }
        }
        ("GdkX11Display", Some(("x11", xid))) => {
            if let Ok(xid) = std::ffi::c_ulong::from_str_radix(xid, 16) {
                let foreign: Option<gtk::gdk::Window> = unsafe {
                    from_glib_full(gdk_x11_window_foreign_new_for_display(
                        display.as_ptr(),
                        xid,
                    ))
                };
                if let Some(foreign) = foreign {
                    child.set_transient_for(&foreign);
                }
            }
        }
        _ => {}
    }
}

#[tauri::command]
fn chooser_options(window: WebviewWindow, state: State<'_, Windows>) -> Result<Chooser, String> {
    state.chooser(window.label())
}

#[tauri::command]
async fn chooser_list(
    window: WebviewWindow,
    state: State<'_, Windows>,
    location: String,
    filter: Option<usize>,
    hidden: bool,
) -> Result<Listing, String> {
    let chooser = state.chooser(window.label())?;
    super::blocking(move || chooser.list(&location, filter, hidden)).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Confirmation {
    replace_name: String,
}

#[tauri::command]
async fn chooser_confirm(
    window: WebviewWindow,
    state: State<'_, Windows>,
    selection: Selection,
) -> Result<Option<Confirmation>, String> {
    let chooser = state.chooser(window.label())?;
    match super::blocking(move || chooser.confirm(selection)).await? {
        Ok(results) => {
            state.finish(window.label(), (0, results));
            Ok(None)
        }
        Err(replace_name) => Ok(Some(Confirmation { replace_name })),
    }
}

#[tauri::command]
fn chooser_cancel(window: WebviewWindow, state: State<'_, Windows>) {
    state.finish(window.label(), (1, Options::new()));
}

pub fn run() {
    let app_handle = Arc::new(OnceLock::new());
    let portal = Portal(app_handle.clone());
    // GTK can query the public portal during initialization. Own our name before GTK
    // starts, since the public portal may be waiting for our D-Bus activation.
    let connection = async_runtime::block_on(async {
        zbus::connection::Builder::session()?
            .serve_at(PATH, portal)?
            .name(NAME)?
            .build()
            .await
    })
    .expect("无法注册 Pudding 文件选择门户");
    let mut context = tauri::generate_context!();
    context.config_mut().app.windows.clear();
    context.config_mut().identifier.push_str(".chooser");
    tauri::Builder::default()
        .manage(Windows::default())
        .setup(move |app| {
            let handle = app.handle().clone();
            let _ = app_handle.set(handle.clone());
            async_runtime::spawn(async move {
                if let Err(error) = monitor_connection(connection).await {
                    eprintln!("Pudding 文件选择门户：{error}");
                }
                handle.exit(1);
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            chooser_options,
            chooser_list,
            chooser_confirm,
            chooser_cancel
        ])
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                window
                    .state::<Windows>()
                    .finish(window.label(), (1, Options::new()));
            }
        })
        .build(context)
        .expect("无法启动 Pudding 文件选择门户")
        .run(|_, event| {
            if let tauri::RunEvent::ExitRequested {
                api, code: None, ..
            } = event
            {
                api.prevent_exit();
            }
        });
}

async fn monitor_connection(connection: zbus::Connection) -> zbus::Result<()> {
    let mut messages = zbus::MessageStream::from(&connection);
    use zbus::export::futures_core::Stream;
    while let Some(message) =
        std::future::poll_fn(|cx| std::pin::Pin::new(&mut messages).poll_next(cx)).await
    {
        message?;
    }
    Err(zbus::Error::Failure("D-Bus session disconnected".into()))
}
