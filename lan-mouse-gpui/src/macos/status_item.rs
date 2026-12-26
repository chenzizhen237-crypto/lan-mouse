//! The item in the menu bar.

use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained, runtime::AnyObject, sel,
};
use objc2_app_kit::{
    NSControlStateValueOff, NSControlStateValueOn, NSImage, NSMenu, NSMenuItem, NSMenuItemBadge,
    NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{NSBundle, NSObject, NSObjectProtocol, NSSize, NSString};

use crate::menu::{Action, MenuItem};

const ICON_SIZE: f64 = 22.;

define_class!(
    // SAFETY: NSObject has no requirements for its subclasses
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "LanMouseGpuiMenuTarget"]
    #[ivars = async_channel::Sender<usize>]
    struct Target;

    // SAFETY: NSObjectProtocol has no requirements
    unsafe impl NSObjectProtocol for Target {}

    impl Target {
        // SAFETY: the signature is that of an action
        #[unsafe(method(choose:))]
        fn choose(&self, item: &NSMenuItem) {
            // handled later, as the menu may still use the application
            let _ = self.ivars().try_send(item.tag() as usize);
        }
    }
);

pub struct StatusItem {
    item: Retained<NSStatusItem>,
    /// only referenced weakly by the menu items
    target: Retained<Target>,
    shown: Vec<MenuItem>,
}

impl StatusItem {
    /// Also returns the indices of the items the user chooses.
    pub fn new() -> Option<(Self, async_channel::Receiver<usize>)> {
        let mtm = MainThreadMarker::new()?;
        let (tx, rx) = async_channel::unbounded();
        let target = Target::alloc(mtm).set_ivars(tx);
        // SAFETY: `init` of NSObject
        let target: Retained<Target> = unsafe { msg_send![super(target), init] };
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        let button = item.button(mtm)?;
        match image() {
            Some(image) => button.setImage(Some(&image)),
            None => button.setTitle(&NSString::from_str("LM")),
        }
        button.setToolTip(Some(&NSString::from_str("Lan Mouse")));
        let this = Self {
            item,
            target,
            shown: vec![],
        };
        Some((this, rx))
    }

    pub fn show(&mut self, items: Vec<MenuItem>) {
        // an open menu would lose its highlight
        if self.shown == items {
            return;
        }
        let mtm = self.target.mtm();
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        for (i, item) in items.iter().enumerate() {
            menu.addItem(&self.menu_item(i, item, mtm));
        }
        self.item.setMenu(Some(&menu));
        self.shown = items;
    }

    pub fn action(&self, index: usize) -> Option<Action> {
        match self.shown.get(index)? {
            MenuItem::Action { action, .. } => *action,
            _ => None,
        }
    }

    fn menu_item(
        &self,
        index: usize,
        item: &MenuItem,
        mtm: MainThreadMarker,
    ) -> Retained<NSMenuItem> {
        let titled = |title: &str| {
            let item = NSMenuItem::new(mtm);
            item.setTitle(&NSString::from_str(title));
            item
        };
        match item {
            MenuItem::Separator => NSMenuItem::separatorItem(mtm),
            MenuItem::State(title) => {
                let item = titled(title);
                item.setEnabled(false);
                item
            }
            MenuItem::Action {
                title,
                detail,
                checked,
                action,
            } => {
                let item = titled(title);
                item.setTag(index as isize);
                item.setEnabled(action.is_some());
                item.setState(if *checked {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
                // SAFETY: the target implements the action and lives as long
                // as the status item
                unsafe {
                    item.setTarget(Some(&self.target as &AnyObject));
                    item.setAction(Some(sel!(choose:)));
                }
                if !detail.is_empty() {
                    set_detail(&item, title, detail);
                }
                item
            }
        }
    }
}

impl Drop for StatusItem {
    fn drop(&mut self) {
        NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
    }
}

fn set_detail(item: &NSMenuItem, title: &str, detail: &str) {
    // new in macOS 14
    if item.respondsToSelector(sel!(setBadge:)) {
        let badge = NSMenuItemBadge::alloc();
        let badge = NSMenuItemBadge::initWithString(badge, &NSString::from_str(detail));
        item.setBadge(Some(&badge));
    } else {
        item.setTitle(&NSString::from_str(&format!("{title}  {detail}")));
    }
}

/// The silhouette adapts to the menu bar. The app icon is used without it.
fn image() -> Option<Retained<NSImage>> {
    let load = |name: &str, kind: &str| {
        let path = NSBundle::mainBundle().pathForResource_ofType(
            Some(&NSString::from_str(name)),
            Some(&NSString::from_str(kind)),
        )?;
        let image = NSImage::initWithContentsOfFile(NSImage::alloc(), &path)?;
        image.setSize(NSSize::new(ICON_SIZE, ICON_SIZE));
        Some(image)
    };
    if let Some(image) = load("menubar-template", "png") {
        image.setTemplate(true);
        return Some(image);
    }
    load("icon", "icns")
}
