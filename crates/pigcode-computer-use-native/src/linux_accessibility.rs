//! Native Linux desktop observation and semantic actions over the AT-SPI accessibility bus.

use std::collections::HashMap;
use std::time::Duration;

use atspi_common::object_ref::ObjectRefOwned;
use atspi_common::{CoordType, Interface, Role, State, StateSet};
use atspi_proxies::accessible::{AccessibleProxy, ObjectRefExt};
use atspi_proxies::action::ActionProxy;
use atspi_proxies::bus::BusProxy;
use atspi_proxies::component::ComponentProxy;
use atspi_proxies::editable_text::EditableTextProxy;
use atspi_proxies::text::TextProxy;
use pigcode_computer_use::{
    ActionExecution, ActionVerification, AppIdentity, AxNode, BackendError, ComputerAction,
    PolicyEngine, RectI32, WindowInfo,
};
use zbus::Connection;
use zbus::fdo::DBusProxy;
use zbus::names::BusName;
use zbus::proxy::CacheProperties;

use crate::{ax_snapshot_prefix, input_window};

pub(super) const OBSERVATION_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_NODES: usize = 150;
const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT: &str = "/org/a11y/atspi/accessible/root";

#[derive(Clone)]
pub(super) struct ElementRef {
    pub window: WindowInfo,
    pub password: bool,
    connection: Connection,
    root: ObjectRefOwned,
    object: ObjectRefOwned,
    role: Role,
    name: String,
}

struct AccessibleWindow {
    window: WindowInfo,
    object: ObjectRefOwned,
}

pub(super) struct X11SnapshotTarget {
    pub window: WindowInfo,
    pub frame_bounds: Option<RectI32>,
    pub unique_title: bool,
}

fn checked_state(role: Role, state: StateSet) -> Option<bool> {
    ((state.contains(State::Checkable)
        || matches!(
            role,
            Role::CheckBox | Role::CheckMenuItem | Role::ToggleButton
        ))
        && !state.contains(State::Indeterminate))
    .then(|| state.contains(State::Checked))
}
fn expanded_state(state: StateSet) -> Option<bool> {
    (state.contains(State::Expandable)
        || state.contains(State::Expanded)
        || state.contains(State::Collapsed))
    .then(|| state.contains(State::Expanded))
}

fn is_showing(state: StateSet) -> bool {
    state.contains(State::Visible | State::Showing)
        && !state.contains(State::Defunct)
        && !state.contains(State::Iconified)
}

fn atspi_error(err: impl std::fmt::Display) -> BackendError {
    BackendError::Execution(format!("Linux AT-SPI: {err}"))
}

fn atspi_preflight(err: impl std::fmt::Display) -> BackendError {
    atspi_error(err).before_delivery()
}

async fn connect() -> Result<Connection, BackendError> {
    let session = Connection::session().await.map_err(atspi_error)?;
    let bus = BusProxy::new(&session).await.map_err(atspi_error)?;
    let address = bus.get_address().await.map_err(atspi_error)?;
    zbus::connection::Builder::address(address.as_str())
        .map_err(atspi_error)?
        .build()
        .await
        .map_err(atspi_error)
}

async fn registry(connection: &Connection) -> Result<AccessibleProxy<'_>, BackendError> {
    AccessibleProxy::builder(connection)
        .destination(REGISTRY)
        .map_err(atspi_error)?
        .path(ROOT)
        .map_err(atspi_error)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(atspi_error)
}

pub(super) async fn available() -> bool {
    let Ok(connection) = connect().await else {
        return false;
    };
    let Ok(root) = registry(&connection).await else {
        return false;
    };
    root.get_children().await.is_ok()
}

fn object_name(object: &ObjectRefOwned) -> Result<BusName<'static>, BackendError> {
    object
        .name()
        .cloned()
        .map(Into::into)
        .ok_or_else(|| BackendError::NotFound("AT-SPI 元素缺少可验证的应用进程".to_owned()))
}

async fn process_id(connection: &Connection, object: &ObjectRefOwned) -> Result<u32, BackendError> {
    DBusProxy::new(connection)
        .await
        .map_err(atspi_error)?
        .get_connection_unix_process_id(object_name(object)?)
        .await
        .map_err(atspi_error)
}

async fn bounds(connection: &Connection, object: &ObjectRefOwned) -> Option<RectI32> {
    let proxy = ComponentProxy::builder(connection)
        .destination(object_name(object).ok()?)
        .ok()?
        .path(object.path())
        .ok()?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .ok()?;
    let (x, y, w, h) = proxy.get_extents(CoordType::Screen).await.ok()?;
    Some(RectI32::new(
        x,
        y,
        u32::try_from(w).ok()?,
        u32::try_from(h).ok()?,
    ))
}

pub(super) fn read_linux_flatpak_id(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let path = format!("/proc/{pid}/root/.flatpak-info");
    let content = std::fs::read_to_string(path).ok()?;
    let mut in_app_section = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_app_section = trimmed == "[Application]";
            continue;
        }
        if in_app_section && let Some(val) = trimmed.strip_prefix("name=") {
            let id = val.trim();
            if !id.is_empty() {
                return Some(id.to_owned());
            }
        }
    }
    None
}

pub(super) async fn focused_is_password(target_pid: u32) -> bool {
    if target_pid == 0 {
        return false;
    }
    let Ok(connection) = connect().await else {
        return false;
    };
    let Ok(windows) = windows_on_bus(&connection, Some(target_pid)).await else {
        return false;
    };
    let Some(entry) = windows
        .into_iter()
        .find(|w| w.window.is_focused)
        .or_else(|| None)
    else {
        return false;
    };
    let root = entry.object;
    let mut stack = vec![(root.clone(), 0u8)];
    for _ in 0..MAX_NODES {
        let Some((object, depth)) = stack.pop() else {
            break;
        };
        if object.name() != root.name() {
            continue;
        }
        let Ok(proxy) = object.as_accessible_proxy(&connection).await else {
            continue;
        };
        let Ok(state) = proxy.get_state().await else {
            continue;
        };
        if state.contains(State::Defunct) {
            continue;
        }
        if state.contains(State::Focused) {
            return matches!(proxy.get_role().await, Ok(Role::PasswordText));
        }
        if depth < 12
            && let Ok(children) = proxy.get_children().await
        {
            stack.extend(
                children
                    .into_iter()
                    .take(64)
                    .rev()
                    .map(|child| (child, depth + 1)),
            );
        }
    }
    false
}

async fn windows_on_bus(
    connection: &Connection,
    matching_pid: Option<u32>,
) -> Result<Vec<AccessibleWindow>, BackendError> {
    let applications = registry(connection)
        .await?
        .get_children()
        .await
        .map_err(atspi_error)?;
    let mut windows = Vec::new();
    for application in applications.into_iter().take(80) {
        let Ok(pid) = process_id(connection, &application).await else {
            continue;
        };
        if pid == 0 || matching_pid.is_some_and(|expected| expected != pid) {
            continue;
        }
        let Ok(executable) = std::fs::read_link(format!("/proc/{pid}/exe")) else {
            continue;
        };
        let Some(executable) = executable.file_name() else {
            continue;
        };
        let exe_name = executable.to_string_lossy().into_owned();
        let flatpak_id = read_linux_flatpak_id(pid);
        let identity = AppIdentity::Linux {
            desktop_id: None,
            flatpak_id,
            exe_name: exe_name.clone(),
        };
        let excluded =
            pid == std::process::id() || PolicyEngine::hard_block_reason(&identity).is_some();
        let Ok(app) = application.as_accessible_proxy(connection).await else {
            continue;
        };
        let app_name = app.name().await.unwrap_or(exe_name);
        let Ok(children) = app.get_children().await else {
            continue;
        };
        for object in children.into_iter().take(32) {
            if object.name() != application.name() {
                continue;
            }
            let Ok(proxy) = object.as_accessible_proxy(connection).await else {
                continue;
            };
            if !matches!(
                proxy.get_role().await,
                Ok(Role::Frame | Role::Window | Role::Dialog | Role::Alert)
            ) {
                continue;
            }
            let Ok(state) = proxy.get_state().await else {
                continue;
            };
            if !is_showing(state) {
                continue;
            }
            let Some(bus_name) = object.name_as_str() else {
                continue;
            };
            let title = proxy.name().await.unwrap_or_default();
            let is_focused = state.contains(State::Active) || state.contains(State::Focused);
            windows.push(AccessibleWindow {
                window: WindowInfo {
                    window_id: format!("atspi:{bus_name}:{}", object.path_as_str()),
                    pid,
                    title,
                    app_name: app_name.clone(),
                    identity: identity.clone(),
                    bounds: bounds(connection, &object)
                        .await
                        .unwrap_or_else(|| RectI32::new(0, 0, 0, 0)),
                    is_focused,
                    is_minimized: false,
                    is_sensitive_excluded: excluded,
                    subrole: None,
                    text_preview: None,
                    is_main: is_focused,
                    onscreen: true,
                },
                object,
            });
        }
    }
    Ok(windows)
}

pub(super) async fn list_windows() -> Result<Vec<WindowInfo>, BackendError> {
    let connection = connect().await?;
    Ok(windows_on_bus(&connection, None)
        .await?
        .into_iter()
        .map(|entry| entry.window)
        .collect())
}

async fn read_value(
    connection: &Connection,
    object: &ObjectRefOwned,
    password: bool,
) -> Option<String> {
    if password {
        return Some("[REDACTED]".to_owned());
    }
    let proxy = text_proxy(connection, object).await?;
    let count = proxy.character_count().await.ok()?.clamp(0, 120);
    if count == 0 {
        return None;
    }
    proxy
        .get_text(0, count)
        .await
        .ok()
        .filter(|text| !text.is_empty())
}

async fn text_proxy<'a>(
    connection: &'a Connection,
    object: &'a ObjectRefOwned,
) -> Option<TextProxy<'a>> {
    TextProxy::builder(connection)
        .destination(object_name(object).ok()?)
        .ok()?
        .path(object.path())
        .ok()?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .ok()
}

async fn text_matches(
    connection: &Connection,
    object: &ObjectRefOwned,
    expected: &str,
) -> Option<bool> {
    // Reading back a large document is optional and would hold the desktop lease.
    if expected.len() > 64 * 1024 {
        return None;
    }
    let proxy = text_proxy(connection, object).await?;
    let count = proxy.character_count().await.ok()?;
    if usize::try_from(count).ok()? != expected.chars().count() {
        return Some(false);
    }
    Some(count == 0 || proxy.get_text(0, count).await.ok()? == expected)
}

pub(super) async fn snapshot(
    window_id: Option<&str>,
    x11_target: Option<&X11SnapshotTarget>,
    max_depth: u8,
) -> Result<(Vec<AxNode>, HashMap<String, ElementRef>), BackendError> {
    let connection = connect().await?;
    let mut windows =
        windows_on_bus(&connection, x11_target.map(|target| target.window.pid)).await?;
    let entry = if let Some(target) = x11_target {
        let native = &target.window;
        let index = match_x11_window(&windows, target).ok_or_else(|| {
            BackendError::NotFound("无法唯一匹配 X11 窗口与 AT-SPI 对象".to_owned())
        })?;
        let entry = windows.swap_remove(index);
        if entry.window.is_sensitive_excluded || native.is_sensitive_excluded {
            return Err(BackendError::PermissionDenied(
                "目标窗口受桌面操作保护".to_owned(),
            ));
        }
        AccessibleWindow {
            window: native.clone(),
            object: entry.object,
        }
    } else {
        let window = input_window(
            windows.iter().map(|entry| entry.window.clone()).collect(),
            window_id,
            None,
        )?;
        windows
            .into_iter()
            .find(|entry| entry.window.window_id == window.window_id)
            .ok_or_else(|| BackendError::NotFound("AT-SPI 窗口已关闭".to_owned()))?
    };

    let root = entry.object;
    let prefix = ax_snapshot_prefix();
    let mut stack = vec![(root.clone(), 0)];
    let mut nodes = Vec::new();
    let mut refs = HashMap::new();
    for _ in 0..MAX_NODES {
        let Some((object, depth)) = stack.pop() else {
            break;
        };
        if object.name() != root.name() {
            continue;
        }
        let Ok(proxy) = object.as_accessible_proxy(&connection).await else {
            continue;
        };
        let Ok(role) = proxy.get_role().await else {
            continue;
        };
        let Ok(state) = proxy.get_state().await else {
            continue;
        };
        if state.contains(State::Defunct) {
            continue;
        }
        let name = proxy.name().await.unwrap_or_default();
        let password = role == Role::PasswordText;
        let Ok(interfaces) = proxy.get_interfaces().await else {
            continue;
        };
        let id = format!("{prefix}:{}", nodes.len() + 1);
        let supports_press = interfaces.contains(Interface::Action);
        let supports_set_value = !password
            && interfaces.contains(Interface::EditableText)
            && state.contains(State::Editable);
        let mut actions = Vec::new();
        if supports_press
            && let Ok(name) = object_name(&object)
            && let Ok(action_proxy) = ActionProxy::builder(&connection)
                .destination(name)
                .and_then(|b| b.path(object.path()))
                .map(|b| b.cache_properties(CacheProperties::No))
            && let Ok(action_proxy) = action_proxy.build().await
            && let Ok(list) = action_proxy.get_actions().await
        {
            for idx in 0..list.len().min(12) as i32 {
                if let Ok(aname) = action_proxy.get_name(idx).await
                    && !aname.is_empty()
                {
                    actions.push(aname);
                }
            }
        }
        nodes.push(AxNode {
            id: id.clone(),
            role: role.to_string(),
            name: (!name.is_empty()).then(|| name.clone()),
            value: if password || interfaces.contains(Interface::Text) {
                read_value(&connection, &object, password).await
            } else {
                None
            },
            bounds: if interfaces.contains(Interface::Component) {
                bounds(&connection, &object).await
            } else {
                None
            },
            enabled: state.contains(State::Enabled) && state.contains(State::Sensitive),
            focused: state.contains(State::Focused),
            checked: checked_state(role, state),
            expanded: expanded_state(state),
            is_password: password,
            supports_press,
            supports_set_value,
            actions,
        });
        if depth < max_depth.min(16)
            && let Ok(children) = proxy.get_children().await
        {
            stack.extend(
                children
                    .into_iter()
                    .take(MAX_NODES)
                    .rev()
                    .map(|child| (child, depth + 1)),
            );
        }
        refs.insert(
            id,
            ElementRef {
                window: entry.window.clone(),
                connection: connection.clone(),
                root: root.clone(),
                object,
                role,
                name,
                password,
            },
        );
    }
    if nodes.is_empty() {
        return Err(BackendError::NotFound(
            "AT-SPI 未返回可验证的目标窗口".to_owned(),
        ));
    }
    Ok((nodes, refs))
}

pub(super) async fn resolve_node(id: &str, reference: &ElementRef) -> Result<AxNode, BackendError> {
    let conn = &reference.connection;
    let proxy = reference
        .object
        .as_accessible_proxy(conn)
        .await
        .map_err(atspi_error)?;
    let role = proxy.get_role().await.map_err(atspi_error)?;
    let state = proxy.get_state().await.map_err(atspi_error)?;
    if state.contains(State::Defunct) || role != reference.role {
        return Err(BackendError::NotFound(
            "AT-SPI 元素已变更，请重新观察".to_owned(),
        ));
    }
    let name = proxy.name().await.unwrap_or_default();
    let password = role == Role::PasswordText;
    let interfaces = proxy.get_interfaces().await.map_err(atspi_error)?;
    let supports_press = interfaces.contains(Interface::Action);
    let supports_set_value = !password
        && interfaces.contains(Interface::EditableText)
        && state.contains(State::Editable);
    let mut actions = Vec::new();
    if supports_press
        && let Ok(dest) = object_name(&reference.object)
        && let Ok(action_proxy) = ActionProxy::builder(conn)
            .destination(dest)
            .and_then(|b| b.path(reference.object.path()))
            .map(|b| b.cache_properties(CacheProperties::No))
        && let Ok(action_proxy) = action_proxy.build().await
        && let Ok(list) = action_proxy.get_actions().await
    {
        for idx in 0..list.len().min(12) as i32 {
            if let Ok(aname) = action_proxy.get_name(idx).await
                && !aname.is_empty()
            {
                actions.push(aname);
            }
        }
    }
    Ok(AxNode {
        id: id.to_owned(),
        role: role.to_string(),
        name: (!name.is_empty()).then_some(name),
        value: if password || interfaces.contains(Interface::Text) {
            read_value(conn, &reference.object, password).await
        } else {
            None
        },
        bounds: if interfaces.contains(Interface::Component) {
            bounds(conn, &reference.object).await
        } else {
            None
        },
        enabled: state.contains(State::Enabled) && state.contains(State::Sensitive),
        focused: state.contains(State::Focused),
        checked: checked_state(role, state),
        expanded: expanded_state(state),
        is_password: password,
        supports_press,
        supports_set_value,
        actions,
    })
}

fn match_x11_window(windows: &[AccessibleWindow], target: &X11SnapshotTarget) -> Option<usize> {
    let mut title_matches = windows
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.window.title == target.window.title);
    let first = title_matches.next()?;
    if target.unique_title && title_matches.next().is_none() {
        return Some(first.0);
    }
    // X11 reports the client rectangle. AT-SPI providers can include WM decorations.
    let mut bounds_matches = windows.iter().enumerate().filter(|(_, entry)| {
        entry.window.title == target.window.title
            && (entry.window.bounds == target.window.bounds
                || target.frame_bounds == Some(entry.window.bounds))
    });
    let (index, _) = bounds_matches.next()?;
    bounds_matches.next().is_none().then_some(index)
}

pub(super) async fn verify(reference: &ElementRef) -> Result<(), BackendError> {
    let connection = &reference.connection;
    if process_id(connection, &reference.object).await? != reference.window.pid {
        return Err(BackendError::NotFound("AT-SPI 目标进程已变化".to_owned()));
    }
    let element = reference
        .object
        .as_accessible_proxy(connection)
        .await
        .map_err(atspi_error)?;
    let states = element.get_state().await.map_err(atspi_error)?;
    if states.contains(State::Defunct)
        || element.get_role().await.map_err(atspi_error)? != reference.role
        || element.name().await.map_err(atspi_error)? != reference.name
    {
        return Err(BackendError::NotFound(
            "AT-SPI 元素已变化，请重新获取快照".to_owned(),
        ));
    }
    let mut object = reference.object.clone();
    for _ in 0..24 {
        if object == reference.root {
            let root = object
                .as_accessible_proxy(connection)
                .await
                .map_err(atspi_error)?;
            if is_showing(root.get_state().await.map_err(atspi_error)?) {
                return Ok(());
            }
            return Err(BackendError::NotFound(
                "AT-SPI 目标窗口已隐藏或关闭".to_owned(),
            ));
        }
        if object.name() != reference.root.name() {
            break;
        }
        object = object
            .as_accessible_proxy(connection)
            .await
            .map_err(atspi_error)?
            .parent()
            .await
            .map_err(atspi_error)?;
    }
    Err(BackendError::NotFound("AT-SPI 元素已离开原窗口".to_owned()))
}

pub(super) async fn execute(
    reference: &ElementRef,
    action: &ComputerAction,
) -> Result<ActionExecution, BackendError> {
    verify(reference)
        .await
        .map_err(BackendError::before_delivery)?;
    let conn = &reference.connection;
    let element = reference
        .object
        .as_accessible_proxy(conn)
        .await
        .map_err(atspi_preflight)?;
    let state = element.get_state().await.map_err(atspi_preflight)?;
    if !state.contains(State::Enabled) || !state.contains(State::Sensitive) {
        return Err(
            BackendError::Execution("AT-SPI 控件当前不可操作".to_owned()).before_delivery(),
        );
    }
    let interfaces = element.get_interfaces().await.map_err(atspi_preflight)?;
    match action {
        ComputerAction::AxPress { .. }
        | ComputerAction::AxSetChecked { .. }
        | ComputerAction::AxSetExpanded { .. }
            if interfaces.contains(Interface::Action) =>
        {
            let state_goal = match action {
                ComputerAction::AxSetChecked { checked, .. } => Some((false, *checked)),
                ComputerAction::AxSetExpanded { expanded, .. } => Some((true, *expanded)),
                _ => None,
            };
            let read_state = |state| {
                if matches!(state_goal, Some((true, _))) {
                    expanded_state(state)
                } else {
                    checked_state(reference.role, state)
                }
            };
            if let Some((_, desired)) = state_goal {
                let value = read_state(state).ok_or_else(|| {
                    BackendError::NotFound("控件未提供明确的目标状态".into()).before_delivery()
                })?;
                if value == desired {
                    return Ok(ActionExecution::unchanged_state(desired));
                }
            }
            let proxy = ActionProxy::builder(conn)
                .destination(object_name(&reference.object).map_err(BackendError::before_delivery)?)
                .map_err(atspi_preflight)?
                .path(reference.object.path())
                .map_err(atspi_preflight)?
                .cache_properties(CacheProperties::No)
                .build()
                .await
                .map_err(atspi_preflight)?;
            let mut selected = None;
            // GetActions enumerates the slots without relying on the NActions property.
            // GetName returns the non-localized name used to select the action.
            let action_count = proxy
                .get_actions()
                .await
                .map_err(atspi_preflight)?
                .len()
                .min(12) as i32;
            for index in 0..action_count {
                let name = proxy.get_name(index).await.map_err(atspi_preflight)?;
                let name = name.to_ascii_lowercase();
                let exact = match state_goal {
                    Some((true, true)) => name == "expand",
                    Some((true, false)) => name == "collapse",
                    Some((false, true)) => name == "check",
                    Some((false, false)) => name == "uncheck",
                    None => false,
                };
                if exact {
                    selected = Some(index);
                    break;
                }
                let usable = match state_goal {
                    Some((true, _)) => matches!(
                        name.as_str(),
                        "expand or contract"
                            | "expand or collapse"
                            | "expand-collapse"
                            | "activate"
                            | "toggle"
                            | "click"
                    ),
                    Some((false, _)) => {
                        matches!(name.as_str(), "toggle" | "click" | "press" | "activate")
                    }
                    None => matches!(
                        name.as_str(),
                        "click" | "press" | "activate" | "toggle" | "select" | "open"
                    ),
                };
                if usable && selected.is_none() {
                    selected = Some(index);
                }
            }
            let index = selected.ok_or_else(|| {
                BackendError::Execution("控件没有可用的 AT-SPI 点击动作".to_owned())
                    .before_delivery()
            })?;
            if proxy.do_action(index).await.map_err(atspi_error)? {
                if let Some((_, desired)) = state_goal {
                    for _ in 0..8 {
                        if read_state(element.get_state().await.map_err(atspi_error)?)
                            == Some(desired)
                        {
                            return Ok(ActionExecution::verified(
                                format!("已核实控件状态 {desired}"),
                                ActionVerification::ControlStateReadBack,
                            ));
                        }
                        tokio::time::sleep(Duration::from_millis(30)).await;
                    }
                    return Err(BackendError::Execution(
                        "控件状态未达到请求值，请重新观察".into(),
                    ));
                }
                let verification = if matches!(reference.role, Role::CheckBox | Role::ToggleButton)
                {
                    tokio::time::timeout(Duration::from_millis(300), element.get_state())
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .filter(|after| {
                            after.contains(State::Checked) != state.contains(State::Checked)
                        })
                        .map(|_| ActionVerification::ToggleStateChanged)
                } else {
                    None
                };
                Ok(ActionExecution::new("sent AT-SPI press", verification))
            } else {
                Err(BackendError::Execution(
                    "AT-SPI 控件拒绝了点击动作".to_owned(),
                ))
            }
        }
        ComputerAction::AxSetValue { .. } if reference.password => {
            Err(BackendError::PermissionDenied("请手动输入密码字段".to_owned()).before_delivery())
        }
        ComputerAction::AxSetValue { value, .. }
            if interfaces.contains(Interface::EditableText) && state.contains(State::Editable) =>
        {
            let proxy = EditableTextProxy::builder(conn)
                .destination(object_name(&reference.object).map_err(BackendError::before_delivery)?)
                .map_err(atspi_preflight)?
                .path(reference.object.path())
                .map_err(atspi_preflight)?
                .cache_properties(CacheProperties::No)
                .build()
                .await
                .map_err(atspi_preflight)?;
            if proxy.set_text_contents(value).await.map_err(atspi_error)? {
                let verification = tokio::time::timeout(
                    Duration::from_millis(300),
                    text_matches(conn, &reference.object, value),
                )
                .await
                .ok()
                .flatten()
                .unwrap_or(false)
                .then_some(ActionVerification::ValueReadBack);
                Ok(ActionExecution::new("sent AT-SPI value", verification))
            } else {
                Err(BackendError::Execution(
                    "AT-SPI 控件拒绝了文字替换".to_owned(),
                ))
            }
        }
        ComputerAction::AxPerformAction { ax_action, .. }
            if interfaces.contains(Interface::Action) =>
        {
            let proxy = ActionProxy::builder(conn)
                .destination(object_name(&reference.object).map_err(BackendError::before_delivery)?)
                .map_err(atspi_preflight)?
                .path(reference.object.path())
                .map_err(atspi_preflight)?
                .cache_properties(CacheProperties::No)
                .build()
                .await
                .map_err(atspi_preflight)?;
            let want = ax_action.trim().to_ascii_lowercase();
            let count = proxy
                .get_actions()
                .await
                .map_err(atspi_preflight)?
                .len()
                .min(16) as i32;
            let mut matched = None;
            for idx in 0..count {
                let name = proxy.get_name(idx).await.map_err(atspi_preflight)?;
                if name.eq_ignore_ascii_case(&want) {
                    matched = Some(idx);
                    break;
                }
            }
            let idx = matched.ok_or_else(|| {
                BackendError::NotFound(format!("控件不支持 AT-SPI 动作 `{ax_action}`"))
                    .before_delivery()
            })?;
            if proxy.do_action(idx).await.map_err(atspi_error)? {
                Ok(ActionExecution::submitted(format!(
                    "ax_perform_action({ax_action})"
                )))
            } else {
                Err(BackendError::Execution(format!(
                    "AT-SPI 控件拒绝了动作 `{ax_action}`"
                )))
            }
        }
        ComputerAction::AxSelectText {
            text,
            prefix,
            suffix,
            selection_type,
            ..
        } if !reference.password && interfaces.contains(Interface::Text) => {
            let proxy = text_proxy(conn, &reference.object).await.ok_or_else(|| {
                BackendError::NotFound("无法获取 AT-SPI 文本接口".into()).before_delivery()
            })?;
            let count = proxy.character_count().await.map_err(atspi_preflight)?;
            let haystack = if count > 0 {
                proxy.get_text(0, count).await.map_err(atspi_preflight)?
            } else {
                String::new()
            };
            let (utf16_loc, utf16_len) = pigcode_computer_use::resolve_text_selection_range(
                &haystack,
                text,
                prefix.as_deref(),
                suffix.as_deref(),
                *selection_type,
            )
            .map_err(|msg| BackendError::NotFound(msg).before_delivery())?;
            // AT-SPI `set_selection` uses Unicode code point (`char`) offsets, while
            // `resolve_text_selection_range` returns UTF-16 code-unit offsets/lengths.
            let mut u16_acc = 0usize;
            let mut char_start = None;
            let mut char_end = None;
            let total_chars = haystack.chars().count();
            for (char_idx, ch) in haystack.chars().enumerate() {
                if char_start.is_none() && u16_acc >= utf16_loc {
                    char_start = Some(char_idx);
                }
                if char_end.is_none() && u16_acc >= utf16_loc + utf16_len {
                    char_end = Some(char_idx);
                    break;
                }
                u16_acc += ch.len_utf16();
            }
            let start = char_start.unwrap_or(total_chars);
            let end = char_end.unwrap_or(total_chars);
            let ok = if start == end {
                proxy
                    .set_caret_offset(start as i32)
                    .await
                    .map_err(atspi_error)?
            } else if proxy.get_nselections().await.unwrap_or(0) > 0 {
                if proxy
                    .set_selection(0, start as i32, end as i32)
                    .await
                    .unwrap_or(false)
                {
                    true
                } else {
                    proxy
                        .add_selection(start as i32, end as i32)
                        .await
                        .map_err(atspi_error)?
                }
            } else {
                proxy
                    .add_selection(start as i32, end as i32)
                    .await
                    .map_err(atspi_error)?
            };
            if ok {
                Ok(ActionExecution::submitted(format!(
                    "ax_select_text(loc={start}, len={})",
                    end.saturating_sub(start)
                )))
            } else {
                Err(BackendError::Execution(
                    "AT-SPI 拒绝设置文本选区".to_owned(),
                ))
            }
        }
        _ => Err(
            BackendError::Execution("控件未提供相应的 AT-SPI 动作".to_owned()).before_delivery(),
        ),
    }
}
