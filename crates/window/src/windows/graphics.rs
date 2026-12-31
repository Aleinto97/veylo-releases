//! The window's picture, by Direct3D 11: it is laid over whatever else the window shows, as far as it can be seen
//! through. (The player's own layer is under it.)

use std::cell::{Cell, RefCell};
use std::ptr::{null, null_mut};

use veylo_base::com::{check, Failed as Refused, Object};
use veylo_base::graphics::*;
use veylo_base::log;

use super::system::{Handle, Waited};
use crate::Failed;

/// One that waits for its next picture says so.
const TELLS: u32 = 0x40;
/// As many pictures may wait to be shown. (Two: a frame that takes a little too long is no skipped one.)
const AHEAD: u32 = 2;

fn refused(what: &str) -> impl FnOnce(Refused) -> String + '_ {
    move |why| format!("{what}: {why}")
}

/// What draws.
pub struct Graphics {
    pub device: Device,
    pub context: Context,
    pub name: String,
    /// There are no graphics here, and the processor does it.
    pub is_software: bool,
}
impl Graphics {
    /// The one that the main screen hangs on; where there is none, the system's own, on the processor.
    pub fn open() -> Result<Self, String> {
        const KINDS: [(u32, &str); 2] = [
            (Device::CHIP, "the graphics"),
            (Device::PROCESSOR, "the system's own graphics"),
        ];
        let mut why = String::new();
        for (kind, name) in KINDS {
            match Device::open(None, kind, 0) {
                Ok((device, context)) => {
                    let told = device.on().and_then(|adapter| adapter.told());
                    let (name, is_software) =
                        told.unwrap_or_else(|_| ("graphics".into(), kind != Device::CHIP));
                    return Ok(Self {
                        device,
                        context,
                        name,
                        is_software,
                    });
                }
                Err(e) => {
                    why += &format!("{}{name}: {e}", if why.is_empty() { "" } else { "; " });
                }
            }
        }
        Err(format!("Direct3D 11 does not start ({why})"))
    }
    /// The largest side a picture can have.
    pub fn most(&self) -> usize {
        // SAFETY: a plain call.
        match unsafe { self.device.level() } >= LEVEL_11 {
            true => 16384,
            false => 8192,
        }
    }
    /// Why nothing can be drawn any more, if that is so.
    pub fn gone(&self) -> Option<Failed> {
        let why = self.device.works().err()?;
        Some(Failed::Lost(format!("the graphics are gone: {why}")))
    }
}

/// What a picture is shown by, over whatever else is in the window.
struct Over {
    _desk: Desk,
    _tree: Tree,
    _leaf: Leaf,
}
impl Over {
    /// Lays it on top of all of this window.
    ///
    /// # Safety
    /// The window is one of ours.
    unsafe fn new(window: Handle, chain: &Chain) -> Result<Self, String> {
        let desk = Desk::open()?;
        // SAFETY: the caller's.
        let tree = unsafe { desk.hang(window, true) };
        let tree = tree.map_err(refused("no composition of this window"))?;
        let leaf = desk.new_leaf().map_err(refused("no layer"))?;
        // SAFETY: a picture, a layer and a composition that are held.
        unsafe {
            check(leaf.shows(chain.raw())).map_err(refused("the layer's picture"))?;
            check(tree.root(leaf.raw())).map_err(refused("the layer"))?;
            check(desk.commit()).map_err(refused("the composition"))?;
        }
        Ok(Self {
            _desk: desk,
            _tree: tree,
            _leaf: leaf,
        })
    }
}

/// The window's picture.
pub struct Canvas {
    pub graphics: Graphics,
    chain: Chain,
    /// Rung whenever another picture can wait.
    bell: Option<Waited>,
    over: Option<Over>,
    size: Cell<[u32; 2]>,
    target: RefCell<Option<(Texture, Object)>>,
    /// Pictures in a row that could not be shown.
    failures: Cell<u32>,
}
impl Canvas {
    /// # Safety
    /// The window is there for as long as this.
    pub unsafe fn new(graphics: Graphics, window: Handle, size: [u32; 2]) -> Result<Self, String> {
        let size = size.map(|side| side.max(1));
        let factory = graphics.device.on().and_then(|on| on.factory());
        let factory = factory.map_err(refused("no factory"))?;
        let look = |alpha| ChainLook {
            wide: size[0],
            high: size[1],
            format: RGBA8,
            is_stereo: 0,
            samples: 1,
            quality: 0,
            usage: FOR_DRAWING,
            many: AHEAD + 1,
            // (It is as large as the window; where it is not yet, its corner is where the window's is.)
            scaling: 0,
            // `DXGI_SWAP_EFFECT_FLIP_DISCARD`
            effect: 4,
            alpha,
            how: TELLS,
        };
        /// `DXGI_ALPHA_MODE_PREMULTIPLIED`, `DXGI_ALPHA_MODE_IGNORE`
        const SEEN_THROUGH: u32 = 1;
        const SOLID: u32 = 3;
        let device = graphics.device.raw();
        let mut made = null_mut();
        // SAFETY: a place for what is made, which is ours then.
        let chain = unsafe {
            let said = factory.chain(device, &look(SEEN_THROUGH), null_mut(), &mut made);
            Chain::made(said, made)
        };
        let over = chain
            .map_err(refused("no picture for a layer"))
            // SAFETY: the caller's window.
            .and_then(|chain| Ok((unsafe { Over::new(window, &chain) }?, chain)));
        let (over, chain) = match over {
            Ok((over, chain)) => (Some(over), chain),
            Err(why) => {
                // Nothing can lie under it then, but it is there.
                log::warn!("the interface is the window's only picture: {why}");
                // SAFETY: as above.
                let chain = unsafe {
                    let look = look(SOLID);
                    let said = factory.chain_for_window(
                        device,
                        window,
                        &look,
                        null(),
                        null_mut(),
                        &mut made,
                    );
                    // (Alt and Enter are the app's, and so is all else.)
                    let _ = factory.no_keys(window, 1 | 2);
                    Chain::made(said, made).map_err(refused("no picture for the window"))?
                };
                (None, chain)
            }
        };
        // SAFETY: plain calls; the bell is ours to close.
        let bell = unsafe {
            let _ = chain.ahead(AHEAD);
            Waited::new(chain.bell())
        };
        Ok(Self {
            graphics,
            chain,
            bell,
            over,
            size: Cell::new(size),
            target: RefCell::new(None),
            failures: Cell::new(0),
        })
    }
    /// Something may lie under it.
    pub fn is_clear(&self) -> bool {
        self.over.is_some()
    }
    /// Waits until another picture can be made (or until it is clear that nobody will tell).
    pub fn wait(&self) {
        if let Some(bell) = &self.bell {
            bell.comes(100);
        }
    }
    pub fn resize(&self, size: [u32; 2]) -> Result<(), Failed> {
        let size = size.map(|side| side.max(1));
        if self.size.get() == size {
            return Ok(());
        }
        // (Nothing may hold a picture of the old size.)
        self.target.borrow_mut().take();
        // SAFETY: plain calls.
        let said = unsafe {
            self.graphics.context.forget();
            self.graphics.context.flush();
            self.chain.resize(0, size[0], size[1], 0, TELLS)
        };
        match check(said) {
            Ok(()) => {
                self.size.set(size);
                Ok(())
            }
            Err(why) => self.failed("another size of the picture", &why),
        }
    }
    /// The picture that is made now, and how one draws into it.
    pub fn target(&self) -> Result<(Texture, Object), Refused> {
        let mut target = self.target.borrow_mut();
        if let Some(target) = &*target {
            return Ok(target.clone());
        }
        let picture = self.chain.now()?;
        let view = self.graphics.device.new_target(&picture)?;
        *target = Some((picture.clone(), view.clone()));
        Ok((picture, view))
    }
    /// Shows what was drawn, with the screen's next picture.
    pub fn show(&self) -> Result<(), Failed> {
        // SAFETY: a plain call.
        match check(unsafe { self.chain.show(1, 0) }) {
            Ok(()) => {
                self.failures.set(0);
                Ok(())
            }
            Err(why) => self.failed("the picture", &why),
        }
    }
    /// Once is no matter, and the next one may go. Without a device, or time and again, there is no going on.
    fn failed(&self, what: &str, why: &Refused) -> Result<(), Failed> {
        let times = self.failures.get() + 1;
        self.failures.set(times);
        if times == 1 {
            log::warn!("{what}: {why}");
        }
        if GONE.contains(why) || times >= 30 {
            let gone = self.graphics.gone();
            return Err(gone.unwrap_or_else(|| Failed::Lost(format!("{what}: {why}"))));
        }
        Ok(())
    }
}
