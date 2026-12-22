//! App-identified Windows toasts for the unpackaged Browser.

use std::{path::PathBuf, sync::OnceLock};
use windows::{
    core::{w, Interface, GUID, HSTRING, PCWSTR},
    Win32::{
        Foundation::PROPERTYKEY,
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
            StructuredStorage::PROPVARIANT, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
        },
        System::Variant::VT_LPWSTR,
        UI::Shell::{
            FOLDERID_Programs, IShellLinkW, PropertiesSystem::IPropertyStore, SHGetKnownFolderPath,
            SHStrDupW, ShellLink, KF_FLAG_DEFAULT,
        },
    },
};

const APPLICATION_ID: &str = "Remuda.Browser";
const APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};
static REGISTERED: OnceLock<bool> = OnceLock::new();

pub(crate) fn enable() {
    std::thread::spawn(|| {
        REGISTERED.get_or_init(|| register().is_ok());
    });
}

pub(crate) fn post_pairing() -> bool {
    if !REGISTERED.get_or_init(|| register().is_ok()) {
        return false;
    }
    winrt_notification::Toast::new(APPLICATION_ID)
        .title("Remuda Browser paired")
        .text1("The device accepted your cluster invitation.")
        .sound(None)
        .show()
        .is_ok()
}

pub(crate) fn show(id: &str, title: &str, body: &str, sound: bool) {
    let (id, title, body) = (id.to_owned(), title.to_owned(), body.to_owned());
    std::thread::spawn(move || {
        if !REGISTERED.get_or_init(|| register().is_ok()) {
            return;
        }
        let _ = winrt_notification::Toast::new(APPLICATION_ID)
            .title(&title)
            .text1(&body)
            .sound(sound.then_some(winrt_notification::Sound::Default))
            .on_activated(move |_| {
                crate::platform::notifications::activate(id.clone());
                Ok(())
            })
            .show();
    });
}

fn register() -> Result<(), Box<dyn std::error::Error>> {
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }
    // COM is initialized only for this dedicated worker.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    let _apartment = Apartment;
    let programs = unsafe { SHGetKnownFolderPath(&FOLDERID_Programs, KF_FLAG_DEFAULT, None)? };
    use std::os::windows::ffi::OsStringExt as _;
    let folder = std::ffi::OsString::from_wide(unsafe { programs.as_wide() });
    unsafe { CoTaskMemFree(Some(programs.0.cast())) };
    let path = PathBuf::from(folder).join("Remuda Browser Notifications.lnk");
    let executable = wide(std::env::current_exe()?);
    let path = wide(path);
    let property = app_id_property()?;
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(PCWSTR(executable.as_ptr()))?;
        link.SetDescription(w!("Remuda Browser"))?;
        let store: IPropertyStore = link.cast()?;
        store.SetValue(&APP_USER_MODEL_ID, &property)?;
        store.Commit()?;
        link.cast::<IPersistFile>()?
            .Save(PCWSTR(path.as_ptr()), true)?;
    }
    Ok(())
}

fn app_id_property() -> windows::core::Result<PROPVARIANT> {
    let app_id = HSTRING::from(APPLICATION_ID);
    let mut property = PROPVARIANT::default();
    // SHStrDupW uses the COM allocator. PROPVARIANT owns the copy and
    // releases it with PropVariantClear when dropped.
    unsafe {
        let owned_id = SHStrDupW(PCWSTR(app_id.as_ptr()))?;
        let value = &mut *property.Anonymous.Anonymous;
        value.vt = VT_LPWSTR;
        value.Anonymous.pwszVal = owned_id;
    }
    Ok(property)
}

fn wide(path: PathBuf) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn windows_notification_app_id_survives_until_property_is_dropped() {
        let property = super::app_id_property().unwrap();
        assert_eq!(property.vt(), super::VT_LPWSTR);
        let value = unsafe { property.Anonymous.Anonymous.Anonymous.pwszVal.to_string() };
        assert_eq!(value.unwrap(), super::APPLICATION_ID);
        drop(property);
    }
}
