//! What a control is known by from frame to frame, and in which layer it lies.

use std::hash::{Hash, Hasher};

use crate::quick::Quick;

/// The same thing in the next frame has the same.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id(u64);
impl Id {
    pub const NULL: Self = Self(u64::MAX);
    /// From something that nobody else is made from.
    pub fn unique(of: impl Hash) -> Self {
        let mut hash = Quick::default();
        of.hash(&mut hash);
        Self(hash.finish())
    }
    /// One for a part of it.
    #[must_use]
    pub fn with(self, part: impl Hash) -> Self {
        Self::unique((self.0, Self::unique(part).0))
    }
}
impl std::fmt::Debug for Id {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "id_{:016x}", self.0)
    }
}

/// Which layers lie over which.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Order {
    Background,
    Middle,
    Foreground,
    Tooltip,
    Debug,
}
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct LayerId {
    pub order: Order,
    pub id: Id,
}
impl LayerId {
    pub fn new(order: Order, id: Id) -> Self {
        Self { order, id }
    }
    /// Where the screen itself is.
    pub fn background() -> Self {
        Self::new(Order::Background, Id::unique("background"))
    }
}
