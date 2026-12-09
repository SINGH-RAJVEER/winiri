//! The boolean Night light setting used by Windows Quick Settings.

use std::ffi::c_void;
use std::ptr::null_mut;

use windows::core::{IInspectable, IInspectable_Vtbl, Interface, Type, HRESULT, HSTRING};
use windows::Foundation::{IPropertyValue, PropertyValue, TypedEventHandler};
use windows::Win32::System::WinRT::RoActivateInstance;

use crate::providers::Waker;

// Internal WinRT interfaces. The IIDs and method order match the
// SystemSettings.DataModel metadata (also projected by Morphic Windows Native).
windows_core::imp::define_interface!(
    ISettingsDatabase,
    ISettingsDatabase_Vtbl,
    0xd68a97b7_4f47_4cb6_9e1f_a01c1232f755
);

#[repr(C)]
pub struct ISettingsDatabase_Vtbl {
    base: IInspectable_Vtbl,
    get_setting: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT,
}

windows_core::imp::define_interface!(
    ISettingItem,
    ISettingItem_Vtbl,
    0x40c037cc_d8bf_489e_8697_d66baa3221bf
);

#[repr(C)]
pub struct ISettingItem_Vtbl {
    base: IInspectable_Vtbl,
    _id_type_and_policy: [usize; 3],
    is_enabled: unsafe extern "system" fn(*mut c_void, *mut u8) -> HRESULT,
    _applicable_description_and_updating: [usize; 3],
    get_value: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT,
    set_value: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
    _properties_and_invoke: [usize; 3],
    add_changed: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
    remove_changed: unsafe extern "system" fn(*mut c_void, i64) -> HRESULT,
}

pub(super) struct NightLight {
    item: ISettingItem,
    subscription: Option<i64>,
}

impl NightLight {
    pub(super) fn open(waker: Waker, tag: usize) -> windows::core::Result<Self> {
        let database = unsafe {
            RoActivateInstance(&HSTRING::from("SystemSettings.DataModel.SettingsDatabase"))?
                .cast::<ISettingsDatabase>()?
        };
        let id = HSTRING::from("SystemSettings_Display_BlueLight_ManualToggleQuickAction");
        let mut item = null_mut();
        let item: ISettingItem = unsafe {
            (database.vtable().get_setting)(database.as_raw(), hstring_abi(&id), &mut item).ok()?;
            Type::from_abi(item)?
        };
        let handler = TypedEventHandler::<IInspectable, HSTRING>::new(move |_, _| {
            waker.wake(tag);
            Ok(())
        });
        let mut token = 0;
        let subscription =
            unsafe { (item.vtable().add_changed)(item.as_raw(), handler.as_raw(), &mut token) }
                .ok()
                .map(|()| token)
                .map_err(|error| tracing::debug!("night light: subscribing to changes: {error}"))
                .ok();
        Ok(Self { item, subscription })
    }

    pub(super) fn active(&self) -> windows::core::Result<Option<bool>> {
        let mut enabled = 0;
        unsafe { (self.item.vtable().is_enabled)(self.item.as_raw(), &mut enabled).ok()? };
        if enabled == 0 {
            return Ok(None);
        }
        let name = HSTRING::from("Value");
        let mut value = null_mut();
        let value: IInspectable = unsafe {
            (self.item.vtable().get_value)(self.item.as_raw(), hstring_abi(&name), &mut value)
                .ok()?;
            Type::from_abi(value)?
        };
        value.cast::<IPropertyValue>()?.GetBoolean().map(Some)
    }

    pub(super) fn set_active(&self, on: bool) -> windows::core::Result<()> {
        let name = HSTRING::from("Value");
        let value = PropertyValue::CreateBoolean(on)?;
        unsafe {
            (self.item.vtable().set_value)(self.item.as_raw(), hstring_abi(&name), value.as_raw())
                .ok()
        }
    }
}

impl Drop for NightLight {
    fn drop(&mut self) {
        if let Some(token) = self.subscription {
            let _ = unsafe { (self.item.vtable().remove_changed)(self.item.as_raw(), token) };
        }
    }
}

fn hstring_abi(value: &HSTRING) -> *mut c_void {
    // Borrow the HSTRING handle using the same ABI as the generated WinRT bindings.
    unsafe { std::mem::transmute_copy(value) }
}
