use super::{menu_entries, Action, Components, MenuEntry, Notice, Tray};
use objc2::{define_class, msg_send, rc::Retained, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSApplication, NSApplicationActivationPolicy,
    NSCellImagePosition, NSImage, NSMenu, NSMenuItem, NSPasteboard, NSPasteboardTypeString,
    NSStatusBar, NSStatusBarButton, NSVariableStatusItemLength,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSData, NSObject, NSSize, NSString, NSTimer};
use std::{cell::OnceCell, io};

struct Controls {
    button: Retained<NSStatusBarButton>,
    menu: Retained<NSMenu>,
    components: std::cell::Cell<Option<Components>>,
    badge: std::cell::Cell<bool>,
}

#[derive(Default)]
struct TrayState {
    tray: OnceCell<Tray>,
    controls: OnceCell<Controls>,
}

define_class!(
    // SAFETY: NSObject has no subclass requirements; AppKit calls on the main thread.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = TrayState]
    struct TrayActions;

    impl TrayActions {
        #[unsafe(method(selectRemudaAction:))]
        fn select(&self, sender: &NSMenuItem) {
            let Some(action) = Action::from_id(sender.tag() as usize) else {
                return;
            };
            if action == Action::Quit {
                NSApplication::sharedApplication(self.mtm()).stop(None);
            } else if let Some(tray) = self.ivars().tray.get() {
                tray.dispatch(action);
            }
        }

        #[unsafe(method(refreshRemudaTray:))]
        fn tick(&self, _timer: &NSTimer) {
            self.refresh();
        }
    }
);

impl TrayActions {
    fn refresh(&self) {
        if let (Some(tray), Some(controls)) = (self.ivars().tray.get(), self.ivars().controls.get())
        {
            let components = tray.components();
            let badge = super::updates_available();
            if controls.components.replace(Some(components)) != Some(components)
                || controls.badge.get() != badge
            {
                // Keep the visible menu stable during tracking. This timer is in
                // the default run-loop mode, so a rebuild happens after dismissal.
                self.populate_menu(&controls.menu, components);
            }
            controls.badge.set(badge);
            controls.button.setToolTip(Some(if badge {
                ns_string!("Remuda · Updates available")
            } else {
                ns_string!("Remuda")
            }));
            if controls.button.image().is_some() {
                controls.button.setTitle(if badge {
                    ns_string!("•")
                } else {
                    ns_string!("")
                });
            }
            tray.show_notices();
        }
    }

    fn populate_menu(&self, menu: &NSMenu, components: Components) {
        menu.removeAllItems();
        for entry in menu_entries(components) {
            match entry {
                MenuEntry::Action(action) => self.add_action(menu, action),
                MenuEntry::Separator => menu.addItem(&NSMenuItem::separatorItem(self.mtm())),
                MenuEntry::Submenu(title, actions) => {
                    let submenu = NSMenu::new(self.mtm());
                    for action in actions
                        .iter()
                        .copied()
                        .filter(|action| components.shows(*action))
                    {
                        self.add_action(&submenu, action);
                    }
                    // SAFETY: The parent presents a submenu and has no action selector.
                    let parent = unsafe {
                        menu.addItemWithTitle_action_keyEquivalent(
                            &NSString::from_str(title),
                            None,
                            ns_string!(""),
                        )
                    };
                    parent.setSubmenu(Some(&submenu));
                }
            }
        }
    }

    fn add_action(&self, menu: &NSMenu, action: Action) {
        // SAFETY: This selector belongs to the target retained until app.run returns.
        let item = unsafe {
            menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str(action.label()),
                Some(sel!(selectRemudaAction:)),
                ns_string!(""),
            )
        };
        item.setTag(action as isize);
        unsafe { item.setTarget(Some(self)) };
    }
}

pub(super) fn run(tray: Tray) -> io::Result<()> {
    let mtm = MainThreadMarker::new()
        .ok_or_else(|| io::Error::other("the tray requires the main thread"))?;
    let app = NSApplication::sharedApplication(mtm);
    if !app.setActivationPolicy(NSApplicationActivationPolicy::Accessory) {
        return Err(io::Error::other("cannot activate the macOS status menu"));
    }
    let target = TrayActions::alloc(mtm).set_ivars(Default::default());
    // SAFETY: NSObject init takes no arguments and the ivars are initialized.
    let target: Retained<TrayActions> = unsafe { msg_send![super(target), init] };
    let _ = target.ivars().tray.set(tray);
    let menu = NSMenu::new(mtm);
    let status_bar = NSStatusBar::systemStatusBar();
    let item = status_bar.statusItemWithLength(NSVariableStatusItemLength);
    let button = item
        .button(mtm)
        .ok_or_else(|| io::Error::other("cannot create the macOS status menu"))?;
    let bytes = include_bytes!("../../assets/remuda-tray.png");
    if let Some(icon) = NSImage::initWithData(mtm.alloc(), &NSData::with_bytes(bytes)) {
        icon.setSize(NSSize::new(18., 18.));
        icon.setTemplate(true);
        button.setImage(Some(&icon));
        button.setImagePosition(NSCellImagePosition::ImageLeft);
    } else {
        button.setTitle(ns_string!("Remuda"));
    }
    item.setMenu(Some(&menu));
    let _ = target.ivars().controls.set(Controls {
        button,
        menu,
        components: Default::default(),
        badge: Default::default(),
    });
    target.refresh();
    // SAFETY: AppKit runs the timer on this thread and the target implements the selector.
    let timer = unsafe {
        NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
            0.5,
            &target,
            sel!(refreshRemudaTray:),
            None,
            true,
        )
    };
    app.run();
    timer.invalidate();
    status_bar.removeStatusItem(&item);
    Ok(())
}

pub(super) fn show_notice(notice: &Notice) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(notice.title));
    alert.setInformativeText(&NSString::from_str(&notice.text));
    if notice.warning {
        alert.setAlertStyle(NSAlertStyle::Warning);
    }
    alert.addButtonWithTitle(ns_string!("OK"));
    if notice.copy.is_some() {
        alert.addButtonWithTitle(ns_string!("Copy"));
    }
    let result = alert.runModal();
    if let Some(text) = notice
        .copy
        .as_ref()
        .filter(|_| result == NSAlertFirstButtonReturn + 1)
    {
        let clipboard = NSPasteboard::generalPasteboard();
        clipboard.clearContents();
        // SAFETY: This standard pasteboard type is initialized by AppKit.
        clipboard.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
    }
}

pub(super) fn confirm_stop(message: &str) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(ns_string!("Stop Remuda Node"));
    alert.setInformativeText(&NSString::from_str(message));
    alert.addButtonWithTitle(ns_string!("Cancel"));
    alert.addButtonWithTitle(ns_string!("Stop Node"));
    alert.runModal() == NSAlertFirstButtonReturn + 1
}
