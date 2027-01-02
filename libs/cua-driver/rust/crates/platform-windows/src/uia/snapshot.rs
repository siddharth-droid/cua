// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Cua AI, Inc.

use super::UiaNode;
use cua_driver_core::observations::{Observations, SnapshotPayload};
use windows::core::Interface;
use windows::Win32::UI::Accessibility::{
    ExpandCollapseState_Expanded, IAccessible, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, UIA_ExpandCollapsePatternId,
};

pub type Snapshots = Observations<UiaSnapshot>;

#[derive(Debug)]
pub struct RetainedElement {
    ptr: usize,
    pub kind: SnapshotKind,
    pub center: (i32, i32),
    pub rect: Option<(i32, i32, i32, i32)>,
    pub msaa_role: Option<i32>,
    pub in_web_content: bool,
    /// See [`UiaNode::dropdown`].
    pub dropdown: Option<Box<Self>>,
    pub read_while_minimized: bool,
}

impl RetainedElement {
    pub fn as_ptr(&self) -> usize {
        self.ptr
    }

    pub fn is_uia(&self) -> bool {
        self.kind == SnapshotKind::Uia
    }

    pub fn focus_element(&self) -> anyhow::Result<()> {
        if !self.is_uia() {
            anyhow::bail!("element is an MSAA element, not a UIA element");
        }
        let element = unsafe { IUIAutomationElement::from_raw(self.ptr as *mut _) };
        let result = unsafe { element.SetFocus() };
        std::mem::forget(element);
        result.map_err(|e| anyhow::anyhow!("UIA SetFocus failed: {e}"))
    }

    /// The native control associated with the snapshot's rectangle. Looking
    /// it up by point now could silently substitute a newly covering sibling.
    pub(crate) fn cached_native_window_handle(&self) -> Option<u64> {
        if !self.is_uia() || self.ptr == 0 {
            return None;
        }
        // SAFETY: this retained reference owns the interface for the call.
        let element = std::mem::ManuallyDrop::new(unsafe {
            IUIAutomationElement::from_raw(self.ptr as *mut _)
        });
        unsafe { element.CachedNativeWindowHandle() }
            .ok()
            .filter(|handle| !handle.0.is_null())
            .map(|handle| handle.0 as u64)
    }

    pub(crate) fn cached_control_type(
        &self,
    ) -> Option<windows::Win32::UI::Accessibility::UIA_CONTROLTYPE_ID> {
        if !self.is_uia() || self.ptr == 0 {
            return None;
        }
        // SAFETY: this retained reference owns the interface for the call.
        let element = std::mem::ManuallyDrop::new(unsafe {
            IUIAutomationElement::from_raw(self.ptr as *mut _)
        });
        unsafe { element.CachedControlType() }.ok()
    }

    /// Whether this is a tab of the browser itself, not of a page it shows.
    pub(crate) fn is_browser_tab(&self) -> bool {
        !self.in_web_content
            && self.cached_control_type()
                == Some(windows::Win32::UI::Accessibility::UIA_TabItemControlTypeId)
    }

    /// Read the admitted element's own HWND without asking its provider to focus.
    /// Windowless UIA elements have no native keyboard message target.
    pub fn native_window_handle(&self) -> Option<u64> {
        if !self.is_uia() || self.ptr == 0 {
            return None;
        }
        let element = unsafe { IUIAutomationElement::from_raw(self.ptr as *mut _) };
        let hwnd = unsafe { element.CurrentNativeWindowHandle() }
            .ok()
            .map(|handle| handle.0 as usize as u64)
            .filter(|handle| *handle != 0);
        std::mem::forget(element);
        hwnd
    }

    /// The admitted element's own HWND or, for a windowless UIA element, the
    /// HWND of its nearest raw-view ancestor that has one.
    pub fn nearest_native_window_handle(&self) -> Option<u64> {
        if !self.is_uia() || self.ptr == 0 {
            return None;
        }
        let element = std::mem::ManuallyDrop::new(unsafe {
            IUIAutomationElement::from_raw(self.ptr as *mut _)
        });
        nearest_native_window(&element)
    }

    /// The element's live `IsEnabled`. `None` for an MSAA element or when UIA
    /// cannot read it.
    pub fn element_is_enabled(&self) -> Option<bool> {
        if !self.is_uia() || self.ptr == 0 {
            return None;
        }
        let element = std::mem::ManuallyDrop::new(unsafe {
            IUIAutomationElement::from_raw(self.ptr as *mut _)
        });
        unsafe { element.CurrentIsEnabled() }
            .ok()
            .map(|value| value.as_bool())
    }

    /// The element's live `IsKeyboardFocusable`. `None` for an MSAA element or
    /// when UIA cannot read it.
    pub fn element_is_keyboard_focusable(&self) -> Option<bool> {
        if !self.is_uia() || self.ptr == 0 {
            return None;
        }
        let element = std::mem::ManuallyDrop::new(unsafe {
            IUIAutomationElement::from_raw(self.ptr as *mut _)
        });
        unsafe { element.CurrentIsKeyboardFocusable() }
            .ok()
            .map(|value| value.as_bool())
    }

    pub fn element_has_keyboard_focus(&self) -> Option<bool> {
        if !self.is_uia() {
            return None;
        }
        let element = unsafe { IUIAutomationElement::from_raw(self.ptr as *mut _) };
        let focused = unsafe { element.CurrentHasKeyboardFocus() }
            .ok()
            .map(|value| value.as_bool());
        std::mem::forget(element);
        focused
    }

    /// The AutomationId of the element that contains this one.
    pub(crate) fn parent_automation_id(&self) -> Option<String> {
        if !self.is_uia() || self.ptr == 0 {
            return None;
        }
        // SAFETY: this retained reference owns the interface for the call.
        let element = std::mem::ManuallyDrop::new(unsafe {
            IUIAutomationElement::from_raw(self.ptr as *mut _)
        });
        let read = super::nav::with_client(|client| unsafe {
            let walker = client.automation.ControlViewWalker().ok()?;
            let parent = walker.GetParentElement(&*element).ok()?;
            Some(parent.CurrentAutomationId().ok()?.to_string())
        });
        read.ok().flatten()
    }

    /// The state of this option's [`Self::dropdown`]. `None` when the option is
    /// gone, has another name or is in another dropdown.
    pub(super) fn dropdown_state(&self) -> Option<Dropdown> {
        let held = self.dropdown.as_ref()?;
        if !self.is_uia() || self.ptr == 0 || held.ptr == 0 {
            return None;
        }
        // SAFETY: these retained references own the interfaces for the call.
        let (option, combo) = unsafe {
            (
                std::mem::ManuallyDrop::new(IUIAutomationElement::from_raw(self.ptr as *mut _)),
                std::mem::ManuallyDrop::new(IUIAutomationElement::from_raw(held.ptr as *mut _)),
            )
        };
        if unsafe { option.CurrentAriaRole() }.ok()? == "option" {
            return Some(Dropdown::DrawnOnPage);
        }
        if unsafe { option.CurrentName() }.ok()? != unsafe { option.CachedName() }.ok()? {
            return None;
        }
        let read = super::nav::with_client(|client| unsafe {
            let automation = &client.automation;
            let walker = automation.ControlViewWalker().ok()?;
            let is_held = |element: &IUIAutomationElement| {
                automation
                    .CompareElements(element, &*combo)
                    .is_ok_and(|same| same.as_bool())
            };
            let parent = walker.GetParentElement(&*option).ok()?;
            // An `<optgroup>` can be in between.
            if !is_held(&parent) && !is_held(&walker.GetParentElement(&parent).ok()?) {
                return None;
            }
            if !combo.CurrentIsEnabled().ok()?.as_bool() {
                return Some(Dropdown::Disabled);
            }
            let pattern: IUIAutomationExpandCollapsePattern = combo
                .GetCurrentPatternAs(UIA_ExpandCollapsePatternId)
                .ok()?;
            let open = pattern.CurrentExpandCollapseState().ok()? == ExpandCollapseState_Expanded;
            Some(if open {
                Dropdown::Open
            } else {
                Dropdown::Closed
            })
        });
        read.ok().flatten()
    }
}

pub(crate) enum Dropdown {
    /// An ARIA combo box. A `<select>` shows its list in a window of its own.
    DrawnOnPage,
    Disabled,
    /// Chromium keeps the options of a closed list, but may not update them.
    Closed,
    Open,
}

/// The element's own HWND or that of its nearest raw-view ancestor with one.
pub(super) fn nearest_native_window(element: &IUIAutomationElement) -> Option<u64> {
    let handle_of = |element: &IUIAutomationElement| {
        unsafe { element.CurrentNativeWindowHandle() }
            .ok()
            .map(|handle| handle.0 as usize as u64)
            .filter(|handle| *handle != 0)
    };
    handle_of(element).or_else(|| {
        let read = super::nav::with_client(|client| unsafe {
            let walker = client.automation.RawViewWalker().ok()?;
            let mut current = walker.GetParentElement(element).ok()?;
            for _ in 0..64 {
                if let Some(hwnd) = handle_of(&current) {
                    return Some(hwnd);
                }
                current = walker.GetParentElement(&current).ok()?;
            }
            None
        });
        read.ok().flatten()
    })
}

impl Clone for RetainedElement {
    fn clone(&self) -> Self {
        if self.ptr != 0 {
            unsafe {
                match self.kind {
                    SnapshotKind::Uia => {
                        let iface = IUIAutomationElement::from_raw(self.ptr as *mut _);
                        let dup = iface.clone();
                        std::mem::forget(iface);
                        std::mem::forget(dup);
                    }
                    SnapshotKind::Msaa => {
                        let iface = IAccessible::from_raw(self.ptr as *mut _);
                        let dup = iface.clone();
                        std::mem::forget(iface);
                        std::mem::forget(dup);
                    }
                }
            }
        }
        Self {
            ptr: self.ptr,
            kind: self.kind,
            center: self.center,
            rect: self.rect,
            msaa_role: self.msaa_role,
            in_web_content: self.in_web_content,
            dropdown: self.dropdown.clone(),
            read_while_minimized: self.read_while_minimized,
        }
    }
}

impl Drop for RetainedElement {
    fn drop(&mut self) {
        if self.ptr != 0 {
            unsafe {
                match self.kind {
                    SnapshotKind::Uia => drop(IUIAutomationElement::from_raw(self.ptr as *mut _)),
                    SnapshotKind::Msaa => drop(IAccessible::from_raw(self.ptr as *mut _)),
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotKind {
    Uia,
    Msaa,
}

pub struct UiaSnapshot {
    elements: Vec<RetainedElement>,
}

impl UiaSnapshot {
    /// Take every walker reference out of `nodes`. Indexed nodes become the
    /// snapshot's elements; the rest (content-only rows) are released here.
    /// Each `element_ptr` is zeroed, so the nodes no longer own anything.
    pub fn from_nodes(nodes: &mut [UiaNode], kind: SnapshotKind) -> Self {
        let mut elements: Vec<RetainedElement> = Vec::new();
        for node in nodes.iter_mut() {
            let ptr = std::mem::take(&mut node.element_ptr);
            let element = RetainedElement {
                ptr,
                kind,
                center: (node.center_x, node.center_y),
                rect: node.rect,
                msaa_role: node.msaa_role,
                in_web_content: node.in_web_content,
                dropdown: node
                    .dropdown
                    .and_then(|combo| elements.get(combo).cloned())
                    .map(Box::new),
                read_while_minimized: false,
            };
            if node.element_index.is_some() {
                elements.push(element);
            } else {
                drop(element);
            }
        }
        Self { elements }
    }

    pub fn with_read_while_minimized(mut self, minimized: bool) -> Self {
        for element in &mut self.elements {
            element.read_while_minimized = minimized;
        }
        self
    }
}

impl SnapshotPayload for UiaSnapshot {
    type Element = RetainedElement;

    fn len(&self) -> usize {
        self.elements.len()
    }

    fn retain(&self, index: usize) -> Option<Self::Element> {
        self.elements
            .get(index)
            .filter(|element| element.ptr != 0)
            .cloned()
    }
}

#[cfg(test)]
#[path = "snapshot_uaf_repro.rs"]
mod snapshot_uaf_repro;
