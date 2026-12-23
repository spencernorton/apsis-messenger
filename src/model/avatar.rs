use std::cell::RefCell;
use std::rc::Rc;

use gtk::glib;

/// The file of a profile photo. Copies share it, so once one of them has downloaded the photo,
/// the others find it on the disk.
#[derive(Clone, Debug, glib::Boxed)]
#[boxed_type(name = "Avatar", nullable)]
pub(crate) struct Avatar(pub(crate) Rc<RefCell<tdlib::types::File>>);

impl From<tdlib::types::ChatPhotoInfo> for Avatar {
    fn from(chat_photo_info: tdlib::types::ChatPhotoInfo) -> Self {
        Self(Rc::new(RefCell::new(chat_photo_info.small)))
    }
}

impl From<tdlib::types::ProfilePhoto> for Avatar {
    fn from(profile_photo: tdlib::types::ProfilePhoto) -> Self {
        Self(Rc::new(RefCell::new(profile_photo.small)))
    }
}

impl PartialEq for Avatar {
    fn eq(&self, other: &Self) -> bool {
        self.0.borrow().id == other.0.borrow().id
    }
}
