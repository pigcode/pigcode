//! UI Automation snapshots and actions confined to a verified HWND and process.

use std::collections::HashMap;

use pigcode_computer_use::{
    ActionExecution, ActionVerification, AxNode, BackendError, ComputerAction, RectI32, WindowInfo,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded, IUIAutomation,
    IUIAutomation2, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationTreeWalker,
    IUIAutomationValuePattern, ToggleState, ToggleState_Off, ToggleState_On, UIA_CONTROLTYPE_ID,
    UIA_CheckBoxControlTypeId, UIA_ExpandCollapsePatternId, UIA_InvokePatternId,
    UIA_LegacyIAccessiblePatternId, UIA_SelectionItemPatternId, UIA_TogglePatternId,
    UIA_TreeItemControlTypeId, UIA_ValuePatternId,
};
use windows::core::{BSTR, HSTRING, Interface};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, STATE_SYSTEM_CHECKED, STATE_SYSTEM_COLLAPSED, STATE_SYSTEM_EXPANDED,
    STATE_SYSTEM_MIXED,
};

use crate::ax_snapshot_prefix;

const MAX_NODES: usize = 150;

#[derive(Clone)]
pub(super) struct ElementRef {
    pub window: WindowInfo,
    pub password: bool,
    path: Vec<usize>,
    identity: ElementIdentity,
}

#[derive(Clone, PartialEq, Eq)]
struct ElementIdentity {
    runtime_id: Vec<i32>,
    control_type: UIA_CONTROLTYPE_ID,
    automation_id: String,
    name: String,
    password: bool,
}

struct Apartment {
    needs_uninit: bool,
}

impl Apartment {
    fn enter() -> Result<Self, BackendError> {
        const RPC_E_CHANGED_MODE: windows::core::HRESULT =
            windows::core::HRESULT(0x8001_0106u32 as i32);
        // SAFETY: this is called on a blocking worker; the guard balances COM on that thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == RPC_E_CHANGED_MODE {
            return Ok(Self {
                needs_uninit: false,
            });
        }
        hr.ok().map_err(uia_error)?;
        Ok(Self { needs_uninit: true })
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.needs_uninit {
            // SAFETY: apartment initialization succeeded on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

struct OwnedArray(*mut SAFEARRAY);

impl Drop for OwnedArray {
    fn drop(&mut self) {
        // SAFETY: GetRuntimeId transfers ownership of the non-null SAFEARRAY to the caller.
        drop(unsafe { SafeArrayDestroy(self.0) });
    }
}

fn uia_error(err: windows::core::Error) -> BackendError {
    BackendError::Execution(format!("Windows UI Automation: {err}"))
}

fn runtime_id(element: &IUIAutomationElement) -> Result<Vec<i32>, BackendError> {
    // SAFETY: the COM object and its apartment outlive the returned array.
    let array = unsafe { element.GetRuntimeId() }.map_err(uia_error)?;
    if array.is_null() {
        return Err(BackendError::NotFound("UIA 元素缺少运行时身份".to_owned()));
    }
    let array = OwnedArray(array);
    let first = unsafe { SafeArrayGetLBound(array.0, 1) }.map_err(uia_error)?;
    let last = unsafe { SafeArrayGetUBound(array.0, 1) }.map_err(uia_error)?;
    if last < first || first.abs_diff(last) > 64 {
        return Err(BackendError::NotFound("UIA 运行时身份无效".to_owned()));
    }
    (first..=last)
        .map(|index| {
            let mut value: i32 = 0;
            // SAFETY: GetRuntimeId returns a one-dimensional array of signed 32-bit integers.
            unsafe { SafeArrayGetElement(array.0, &index, (&raw mut value).cast()) }
                .map_err(uia_error)?;
            Ok(value)
        })
        .collect()
}

fn identity(element: &IUIAutomationElement) -> Result<ElementIdentity, BackendError> {
    Ok(ElementIdentity {
        runtime_id: runtime_id(element)?,
        control_type: unsafe { element.CurrentControlType() }.map_err(uia_error)?,
        automation_id: unsafe { element.CurrentAutomationId() }
            .map_err(uia_error)?
            .to_string(),
        name: unsafe { element.CurrentName() }
            .map_err(uia_error)?
            .to_string(),
        password: unsafe { element.CurrentIsPassword() }
            .map_err(uia_error)?
            .as_bool(),
    })
}

fn open_window(
    window: &WindowInfo,
) -> Result<(IUIAutomationTreeWalker, IUIAutomationElement), BackendError> {
    let handle: usize = window
        .window_id
        .parse()
        .map_err(|_| BackendError::NotFound("无效的 Windows 窗口 ID".to_owned()))?;
    // SAFETY: the caller has already identified the live HWND and this thread owns a COM apartment.
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
            .map_err(uia_error)?;
    if let Ok(automation) = automation.cast::<IUIAutomation2>() {
        // SAFETY: bound native provider calls on this live automation client.
        unsafe {
            automation.SetConnectionTimeout(1_500).map_err(uia_error)?;
            automation.SetTransactionTimeout(3_000).map_err(uia_error)?;
        }
    }
    let root =
        unsafe { automation.ElementFromHandle(HWND(handle as *mut _)) }.map_err(uia_error)?;
    if unsafe { root.CurrentProcessId() }.map_err(uia_error)? as u32 != window.pid {
        return Err(BackendError::NotFound(
            "窗口的 UI Automation 进程发生变化".to_owned(),
        ));
    }
    let walker = unsafe { automation.ControlViewWalker() }.map_err(uia_error)?;
    Ok((walker, root))
}

struct Snapshot<'a> {
    prefix: String,
    window: &'a WindowInfo,
    max_depth: usize,
    rows: Vec<AxNode>,
    refs: HashMap<String, ElementRef>,
    visited: usize,
}

impl Snapshot<'_> {
    fn append(
        &mut self,
        walker: &IUIAutomationTreeWalker,
        element: &IUIAutomationElement,
        path: &mut Vec<usize>,
    ) {
        self.visited += 1;
        if self.visited > MAX_NODES
            || !matches!(unsafe { element.CurrentProcessId() }, Ok(pid) if pid as u32 == self.window.pid)
        {
            return;
        }
        let Ok(identity) = identity(element) else {
            return;
        };
        let id = format!("{}:{}", self.prefix, self.rows.len() + 1);
        let value_source = if identity.password {
            None
        } else {
            value_pattern(element)
        };
        let value = if identity.password {
            Some("[REDACTED]".to_owned())
        } else {
            value_source
                .as_ref()
                .and_then(|pattern| unsafe { pattern.CurrentValue() }.ok())
                .map(|s| s.to_string().chars().take(120).collect::<String>())
                .filter(|s| !s.is_empty())
        };
        let bounds = unsafe { element.CurrentBoundingRectangle() }
            .ok()
            .map(|bounds| {
                RectI32::new(
                    bounds.left,
                    bounds.top,
                    bounds.right.saturating_sub(bounds.left).max(0) as u32,
                    bounds.bottom.saturating_sub(bounds.top).max(0) as u32,
                )
            });
        let role = unsafe { element.CurrentLocalizedControlType() }.map_or_else(
            |_| format!("UIA {}", identity.control_type.0),
            |role| role.to_string(),
        );
        let supports_press = press_pattern(element).is_some();
        let supports_set_value = value_source.as_ref().is_some_and(is_writable)
            && (!is_native_winforms_control(element, "EDIT") || legacy_pattern(element).is_some());
        let mut actions = Vec::new();
        if supports_press {
            actions.push("Invoke".to_owned());
        }
        if supports_set_value {
            actions.push("SetValue".to_owned());
        }
        if control_state(element, false).is_some() {
            actions.push("Toggle".to_owned());
        }
        if control_state(element, true).is_some() {
            actions.push("ExpandCollapse".to_owned());
        }
        self.rows.push(AxNode {
            id: id.clone(),
            role,
            name: (!identity.name.is_empty()).then(|| identity.name.clone()),
            value,
            bounds,
            checked: control_state(element, false),
            expanded: control_state(element, true),
            enabled: unsafe { element.CurrentIsEnabled() }.is_ok_and(|v| v.as_bool()),
            focused: unsafe { element.CurrentHasKeyboardFocus() }.is_ok_and(|v| v.as_bool()),
            is_password: identity.password,
            supports_press,
            supports_set_value,
            actions,
        });
        self.refs.insert(
            id,
            ElementRef {
                window: self.window.clone(),
                path: path.clone(),
                password: identity.password,
                identity,
            },
        );

        if path.len() == self.max_depth {
            return;
        }
        let mut child = unsafe { walker.GetFirstChildElement(element) };
        for index in 0..MAX_NODES {
            let Ok(node) = child else { break };
            path.push(index);
            self.append(walker, &node, path);
            path.pop();
            if self.visited >= MAX_NODES {
                break;
            }
            child = unsafe { walker.GetNextSiblingElement(&node) };
        }
    }
}

pub(super) fn focused_is_password(window: &WindowInfo) -> bool {
    let Ok(_apartment) = Apartment::enter() else {
        return false;
    };
    // SAFETY: queries the currently focused UIA element inside a live COM apartment with bounded timeouts.
    let Ok(automation): Result<IUIAutomation, _> =
        (unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) })
    else {
        return false;
    };
    if let Ok(automation2) = automation.cast::<IUIAutomation2>() {
        unsafe {
            drop(automation2.SetConnectionTimeout(500));
            drop(automation2.SetTransactionTimeout(500));
        }
    }
    let Ok(focused) = (unsafe { automation.GetFocusedElement() }) else {
        return false;
    };
    let Ok(pid) = (unsafe { focused.CurrentProcessId() }) else {
        return false;
    };
    if pid as u32 != window.pid {
        return false;
    }
    unsafe { focused.CurrentIsPassword() }.is_ok_and(|v| v.as_bool())
}

pub(super) fn snapshot(
    window: &WindowInfo,
    max_depth: u8,
) -> Result<(Vec<AxNode>, HashMap<String, ElementRef>), BackendError> {
    let _apartment = Apartment::enter()?;
    let (walker, root) = open_window(window)?;
    let mut snapshot = Snapshot {
        prefix: ax_snapshot_prefix(),
        window,
        rows: Vec::new(),
        refs: HashMap::new(),
        visited: 0,
        max_depth: usize::from(max_depth.min(16)),
    };
    snapshot.append(&walker, &root, &mut Vec::new());
    if snapshot.rows.is_empty() {
        return Err(BackendError::NotFound(
            "UI Automation 未返回可验证的目标窗口".to_owned(),
        ));
    }
    Ok((snapshot.rows, snapshot.refs))
}

pub(super) fn resolve_node(id: &str, reference: &ElementRef) -> Result<AxNode, BackendError> {
    let _apartment = Apartment::enter()?;
    let (walker, root) = open_window(&reference.window)?;
    let mut element = root;
    for index in &reference.path {
        element = unsafe { walker.GetFirstChildElement(&element) }.map_err(uia_error)?;
        for _ in 0..*index {
            element = unsafe { walker.GetNextSiblingElement(&element) }.map_err(uia_error)?;
        }
    }
    if unsafe { element.CurrentProcessId() }.map_err(uia_error)? as u32 != reference.window.pid {
        return Err(BackendError::NotFound("UIA 元素所属进程已变化".to_owned()));
    }
    let live_id = identity(&element)?;
    if live_id.runtime_id != reference.identity.runtime_id
        || live_id.control_type != reference.identity.control_type
    {
        return Err(BackendError::NotFound(
            "UIA 元素已变更，请重新观察".to_owned(),
        ));
    }
    let value_source = if live_id.password {
        None
    } else {
        value_pattern(&element)
    };
    let value = if live_id.password {
        Some("[REDACTED]".to_owned())
    } else {
        value_source
            .as_ref()
            .and_then(|pattern| unsafe { pattern.CurrentValue() }.ok())
            .map(|s| s.to_string().chars().take(120).collect::<String>())
            .filter(|s| !s.is_empty())
    };
    let bounds = unsafe { element.CurrentBoundingRectangle() }
        .ok()
        .map(|bounds| {
            RectI32::new(
                bounds.left,
                bounds.top,
                bounds.right.saturating_sub(bounds.left).max(0) as u32,
                bounds.bottom.saturating_sub(bounds.top).max(0) as u32,
            )
        });
    let role = unsafe { element.CurrentLocalizedControlType() }.map_or_else(
        |_| format!("UIA {}", live_id.control_type.0),
        |role| role.to_string(),
    );
    let supports_press = press_pattern(&element).is_some();
    let supports_set_value = value_source.as_ref().is_some_and(is_writable)
        && (!is_native_winforms_control(&element, "EDIT") || legacy_pattern(&element).is_some());
    let mut actions = Vec::new();
    if supports_press {
        actions.push("Invoke".to_owned());
    }
    if supports_set_value {
        actions.push("SetValue".to_owned());
    }
    if control_state(&element, false).is_some() {
        actions.push("Toggle".to_owned());
    }
    if control_state(&element, true).is_some() {
        actions.push("ExpandCollapse".to_owned());
    }
    Ok(AxNode {
        id: id.to_owned(),
        role,
        name: (!live_id.name.is_empty()).then_some(live_id.name),
        value,
        bounds,
        checked: control_state(&element, false),
        expanded: control_state(&element, true),
        enabled: unsafe { element.CurrentIsEnabled() }.is_ok_and(|v| v.as_bool()),
        focused: unsafe { element.CurrentHasKeyboardFocus() }.is_ok_and(|v| v.as_bool()),
        is_password: live_id.password,
        supports_press,
        supports_set_value,
        actions,
    })
}

enum PressPattern {
    Invoke(IUIAutomationInvokePattern),
    Toggle(IUIAutomationTogglePattern),
    Select(IUIAutomationSelectionItemPattern),
    Legacy(IUIAutomationLegacyIAccessiblePattern),
}

fn is_native_winforms_control(element: &IUIAutomationElement, native_class: &str) -> bool {
    // SAFETY: both properties query the live UIA element; GetClassNameW only writes to the buffer.
    let Ok(hwnd) = (unsafe { element.CurrentNativeWindowHandle() }) else {
        return false;
    };
    if hwnd.0.is_null() || !unsafe { element.CurrentFrameworkId() }.is_ok_and(|id| id == "WinForm")
    {
        return false;
    }
    let mut class = [0u16; 256];
    let len = unsafe { GetClassNameW(hwnd.0, class.as_mut_ptr(), class.len() as i32) };
    let Ok(class) = String::from_utf16(&class[..len.max(0) as usize]) else {
        return false;
    };
    let mut parts = class.splitn(3, '.');
    parts.next() == Some("WindowsForms10")
        && parts.next() == Some(native_class)
        && parts.next().is_some()
}

fn legacy_pattern(element: &IUIAutomationElement) -> Option<IUIAutomationLegacyIAccessiblePattern> {
    unsafe { element.GetCurrentPatternAs(UIA_LegacyIAccessiblePatternId) }.ok()
}

fn press_pattern(element: &IUIAutomationElement) -> Option<PressPattern> {
    // The generic UIA proxy can take focus when it invokes a native WinForms button.
    if is_native_winforms_control(element, "BUTTON") {
        return legacy_pattern(element)
            .filter(|pattern| {
                unsafe { pattern.CurrentDefaultAction() }.is_ok_and(|name| !name.is_empty())
            })
            .map(PressPattern::Legacy);
    }
    // SAFETY: accesses only the patterns advertised by this live UIA object.
    unsafe {
        element
            .GetCurrentPatternAs(UIA_InvokePatternId)
            .ok()
            .map(PressPattern::Invoke)
            .or_else(|| {
                element
                    .GetCurrentPatternAs(UIA_TogglePatternId)
                    .ok()
                    .map(PressPattern::Toggle)
            })
            .or_else(|| {
                element
                    .GetCurrentPatternAs(UIA_SelectionItemPatternId)
                    .ok()
                    .map(PressPattern::Select)
            })
    }
}

fn value_pattern(element: &IUIAutomationElement) -> Option<IUIAutomationValuePattern> {
    unsafe { element.GetCurrentPatternAs(UIA_ValuePatternId) }.ok()
}

fn is_writable(pattern: &IUIAutomationValuePattern) -> bool {
    unsafe { pattern.CurrentIsReadOnly() }.is_ok_and(|read_only| !read_only.as_bool())
}

fn resolve_action_element(
    reference: &ElementRef,
    inspect_tree: bool,
) -> Result<(IUIAutomationElement, bool), BackendError> {
    let (walker, mut element) = open_window(&reference.window)?;
    let mut native_tree = false;
    for index in &reference.path {
        if inspect_tree && !native_tree {
            native_tree = is_native_winforms_control(&element, "SysTreeView32");
        }
        element = unsafe { walker.GetFirstChildElement(&element) }.map_err(uia_error)?;
        for _ in 0..*index {
            element = unsafe { walker.GetNextSiblingElement(&element) }.map_err(uia_error)?;
        }
    }
    if unsafe { element.CurrentProcessId() }.map_err(uia_error)? as u32 != reference.window.pid
        || identity(&element)? != reference.identity
    {
        return Err(BackendError::NotFound(
            "UIA 元素已变更，请重新观察".to_owned(),
        ));
    }
    if !unsafe { element.CurrentIsEnabled() }
        .map_err(uia_error)?
        .as_bool()
    {
        return Err(BackendError::Execution("UIA 控件当前不可操作".to_owned()));
    }
    Ok((element, native_tree))
}

fn toggle_state(element: &IUIAutomationElement) -> Option<ToggleState> {
    let pattern: IUIAutomationTogglePattern =
        unsafe { element.GetCurrentPatternAs(UIA_TogglePatternId) }.ok()?;
    unsafe { pattern.CurrentToggleState() }.ok()
}

fn control_state(element: &IUIAutomationElement, expanded: bool) -> Option<bool> {
    // SAFETY: called on the owning COM apartment for a live UIA element.
    unsafe {
        if expanded {
            if let Ok(p) = element.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                UIA_ExpandCollapsePatternId,
            ) {
                let state = p.CurrentExpandCollapseState().ok()?;
                return (state == ExpandCollapseState_Expanded
                    || state == ExpandCollapseState_Collapsed)
                    .then_some(state == ExpandCollapseState_Expanded);
            }
            if element.CurrentControlType().ok()? != UIA_TreeItemControlTypeId {
                return None;
            }
            let flags = legacy_pattern(element)?.CurrentState().ok()?;
            return if flags & STATE_SYSTEM_EXPANDED != 0 {
                Some(true)
            } else if flags & STATE_SYSTEM_COLLAPSED != 0 {
                Some(false)
            } else {
                None
            };
        }
        if let Some(state) = toggle_state(element) {
            return (state == ToggleState_On || state == ToggleState_Off)
                .then_some(state == ToggleState_On);
        }
        if element.CurrentControlType().ok()? != UIA_CheckBoxControlTypeId {
            return None;
        }
        let flags = legacy_pattern(element)?.CurrentState().ok()?;
        (flags & STATE_SYSTEM_MIXED == 0).then_some(flags & STATE_SYSTEM_CHECKED != 0)
    }
}

fn set_state(
    element: &IUIAutomationElement,
    expanded: bool,
    desired: bool,
    native_default: bool,
) -> Result<ActionExecution, BackendError> {
    let before = control_state(element, expanded).ok_or_else(|| {
        BackendError::NotFound("控件未提供明确的目标状态".into()).before_delivery()
    })?;
    if before == desired {
        return Ok(ActionExecution::unchanged_state(desired));
    }
    // The WinForms UIA proxy takes foreground focus for Expand/Collapse.
    // The same verified native tree row exposes a focus-preserving MSAA default
    // action. Use it only when the provider reports the expected current state.
    unsafe {
        if native_default {
            let legacy = legacy_pattern(element)
                .filter(|p| {
                    p.CurrentDefaultAction()
                        .is_ok_and(|label| !label.is_empty())
                })
                .ok_or_else(|| {
                    BackendError::NotFound("控件没有可用的后台默认动作".into()).before_delivery()
                })?;
            if expanded
                && !legacy.CurrentState().is_ok_and(|flags| {
                    flags & (STATE_SYSTEM_EXPANDED | STATE_SYSTEM_COLLAPSED)
                        == if before {
                            STATE_SYSTEM_EXPANDED
                        } else {
                            STATE_SYSTEM_COLLAPSED
                        }
                })
            {
                return Err(
                    BackendError::NotFound("树节点展开状态已变化，请重新观察".into())
                        .before_delivery(),
                );
            }
            legacy.DoDefaultAction()
        } else if expanded
            && let Ok(p) = element.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                UIA_ExpandCollapsePatternId,
            )
        {
            if desired { p.Expand() } else { p.Collapse() }
        } else if !expanded
            && let Ok(p) =
                element.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
        {
            p.Toggle()
        } else {
            legacy_pattern(element)
                .ok_or_else(|| BackendError::NotFound("缺少后台状态操作".into()).before_delivery())?
                .DoDefaultAction()
        }
    }
    .map_err(uia_error)?;
    for _ in 0..8 {
        if control_state(element, expanded) == Some(desired) {
            return Ok(ActionExecution::verified(
                format!("已核实控件状态 {desired}"),
                ActionVerification::ControlStateReadBack,
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    Err(BackendError::Execution(
        "控件状态未达到请求值，请重新观察".into(),
    ))
}

pub(super) fn execute(
    reference: &ElementRef,
    action: &ComputerAction,
) -> Result<ActionExecution, BackendError> {
    let _apartment = Apartment::enter().map_err(BackendError::before_delivery)?;
    let inspect_tree = reference.identity.control_type == UIA_TreeItemControlTypeId
        && matches!(action, ComputerAction::AxSetExpanded { .. });
    let (element, native_tree) =
        resolve_action_element(reference, inspect_tree).map_err(BackendError::before_delivery)?;
    match action {
        ComputerAction::AxSetChecked { checked, .. } => set_state(
            &element,
            false,
            *checked,
            is_native_winforms_control(&element, "BUTTON"),
        ),
        ComputerAction::AxSetExpanded { expanded, .. } => {
            set_state(&element, true, *expanded, native_tree)
        }
        ComputerAction::AxPress { .. } => {
            let pattern = press_pattern(&element).ok_or_else(|| {
                BackendError::Execution("控件没有可用的后台 UIA 点击模式".to_owned())
                    .before_delivery()
            })?;
            let before = toggle_state(&element);
            // SAFETY: both the control and its pattern were obtained in this apartment and verified above.
            unsafe {
                match &pattern {
                    PressPattern::Invoke(pattern) => pattern.Invoke(),
                    PressPattern::Toggle(pattern) => pattern.Toggle(),
                    PressPattern::Select(pattern) => pattern.Select(),
                    PressPattern::Legacy(pattern) => pattern.DoDefaultAction(),
                }
            }
            .map_err(uia_error)?;
            let verification = if before.is_some_and(|previous| {
                toggle_state(&element).is_some_and(|current| current != previous)
            }) {
                Some(ActionVerification::ToggleStateChanged)
            } else if let PressPattern::Select(pattern) = &pattern
                && unsafe { pattern.CurrentIsSelected() }.is_ok_and(|selected| selected.as_bool())
            {
                Some(ActionVerification::SelectionConfirmed)
            } else {
                None
            };
            Ok(ActionExecution::new(
                "sent UI Automation press",
                verification,
            ))
        }
        ComputerAction::AxSetValue { value, .. } => {
            if reference.password {
                return Err(
                    BackendError::PermissionDenied("请手动输入密码字段".to_owned())
                        .before_delivery(),
                );
            }
            let pattern = value_pattern(&element).filter(is_writable).ok_or_else(|| {
                BackendError::Execution("控件没有可写的 UIA Value 模式".to_owned())
                    .before_delivery()
            })?;
            if is_native_winforms_control(&element, "EDIT") {
                let legacy = legacy_pattern(&element).ok_or_else(|| {
                    BackendError::Execution("WinForms 控件没有可用的后台设值模式".to_owned())
                        .before_delivery()
                })?;
                if value.contains('\0') {
                    return Err(
                        BackendError::Execution("WinForms 设值不能包含空字符".to_owned())
                            .before_delivery(),
                    );
                }
                unsafe { legacy.SetValue(&HSTRING::from(value.as_str())) }.map_err(uia_error)?;
            } else {
                unsafe { pattern.SetValue(&BSTR::from(value.as_str())) }.map_err(uia_error)?;
            }
            let verification = unsafe { pattern.CurrentValue() }
                .is_ok_and(|current| current == value.as_str())
                .then_some(ActionVerification::ValueReadBack);
            Ok(ActionExecution::new(
                "sent UI Automation value",
                verification,
            ))
        }
        ComputerAction::AxPerformAction { ax_action, .. } => {
            let normalized = ax_action.trim().to_ascii_lowercase();
            match normalized.as_str() {
                "invoke" | "axpress" | "press" | "click" | "default" => execute(
                    reference,
                    &ComputerAction::AxPress {
                        element_id: String::new(),
                    },
                ),
                "expand" => set_state(&element, true, true, native_tree),
                "collapse" => set_state(&element, true, false, native_tree),
                "toggle" => {
                    let current = control_state(&element, false).unwrap_or(false);
                    set_state(
                        &element,
                        false,
                        !current,
                        is_native_winforms_control(&element, "BUTTON"),
                    )
                }
                other => Err(BackendError::NotFound(format!(
                    "Windows UIA 暂不支持自定义动作 `{other}`"
                ))
                .before_delivery()),
            }
        }
        ComputerAction::AxSelectText { .. } => Err(BackendError::Execution(
            "Windows UIA 文本范围选中请改用 ax_set_value 或鼠标/快捷键选择".to_owned(),
        )
        .before_delivery()),
        _ => Err(
            BackendError::Execution("该动作不属于 UI Automation 元素操作".to_owned())
                .before_delivery(),
        ),
    }
}
