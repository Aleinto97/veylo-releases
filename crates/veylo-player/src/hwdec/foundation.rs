//! Media Foundation's objects (`<mfobjects.h>`, `<mftransform.h>`), as far as [`super::mf`] uses them. Their names and
//! their numbers are the system's, so that its papers say what each is.

use std::ffi::c_void;
use std::ptr::{null, null_mut};

use veylo_base::com::{check, Failed, Guid, Object};
use veylo_base::graphics::{Device, Texture};
use veylo_base::library::Library;
use veylo_base::objects;

use crate::system_windows as system;

objects! {
    /// `IMFActivate`: makes a transform.
    Maker 0x7fee9e9a_4a89_47a6_899c_b6a53a70fb67 {
        make = 33 (id: *const Guid, made: *mut *mut c_void) -> i32;
        shut = 34 () -> i32;
    }
    /// `IMFTransform`: a decoder.
    Transform 0xbf94c121_5b05_4e6f_8000_ba598961414d {
        output_info = 7 (stream: u32, info: *mut OutputInfo) -> i32;
        notes = 8 (found: *mut *mut c_void) -> i32;
        output_notes = 10 (stream: u32, found: *mut *mut c_void) -> i32;
        output_offer = 14 (stream: u32, which: u32, found: *mut *mut c_void) -> i32;
        input_type = 15 (stream: u32, its: *mut c_void, how: u32) -> i32;
        output_type = 16 (stream: u32, its: *mut c_void, how: u32) -> i32;
        output_now = 18 (stream: u32, found: *mut *mut c_void) -> i32;
        message = 23 (what: u32, with: usize) -> i32;
        input = 24 (stream: u32, sample: *mut c_void, how: u32) -> i32;
        output = 25 (how: u32, many: u32, outputs: *mut Output, status: *mut u32) -> i32;
    }
    /// `IMFAttributes`: values, each under a name of its own.
    Notes 0x2cd2d921_c447_44a7_a13c_4adabfc247e3 {}
    /// `IMFMediaType`: such values that say what a stream is.
    MediaType 0x44ae0fa8_ea31_4109_8d2e_4cae4997c555 {}
    /// `IMFSample`: a packet, or a picture.
    Sample 0xc40a00f2_b93a_4d80_ae8c_5a1c634f58e4 {
        time = 35 (at: *mut i64) -> i32;
        set_time = 36 (at: i64) -> i32;
        set_length = 38 (long: i64) -> i32;
        many = 39 (many: *mut u32) -> i32;
        buffer = 40 (which: u32, found: *mut *mut c_void) -> i32;
        in_one = 41 (made: *mut *mut c_void) -> i32;
        add = 42 (buffer: *mut c_void) -> i32;
    }
    /// `IMFMediaBuffer`
    Buffer 0x045fa593_8799_42b8_bc8d_8968c6453507 {
        lock = 3 (there: *mut *mut u8, most: *mut u32, long: *mut u32) -> i32;
        unlock = 4 () -> i32;
        set_length = 6 (long: u32) -> i32;
    }
    /// `IMF2DBuffer`
    Lines 0x7dc9d5f9_9ed9_44ec_9bbf_0600bb589fbb {
        lock = 3 (first: *mut *mut u8, line: *mut i32) -> i32;
        unlock = 4 () -> i32;
    }
    /// `IMF2DBuffer2`
    LinesToRead 0x33ae5ea6_4316_436f_8ddd_d73d22f829ec {
        unlock = 4 () -> i32;
        lock = 10 (how: u32, first: *mut *mut u8, line: *mut i32, start: *mut *mut u8, long: *mut u32) -> i32;
    }
    /// `IMFDXGIBuffer`: one that is a picture of the graphics.
    OnChip 0xe7174cfa_1c9e_48b1_8866_626226bfc258 {
        resource = 3 (id: *const Guid, found: *mut *mut c_void) -> i32;
        part = 4 (which: *mut u32) -> i32;
    }
    /// `IMFDXGIDeviceManager`: how a decoder comes to the graphics.
    Manager 0xeb533d5d_2db6_40f8_97a9_494692014f07 {
        reset = 7 (device: *mut c_void, token: u32) -> i32;
    }
    /// `IMFMediaEventGenerator`
    Events 0x2cd0bd52_bcd5_4b89_b62c_eadc0c031e7d {
        next = 3 (how: u32, found: *mut *mut c_void) -> i32;
    }
    /// `IMFMediaEvent`
    Event 0xdf598932_f10c_4e39_bba2_c308f101daa3 {
        kind = 33 (kind: *mut u32) -> i32;
        status = 35 (status: *mut i32) -> i32;
    }
}

/// `MFT_OUTPUT_STREAM_INFO`
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct OutputInfo {
    pub how: u32,
    pub long: u32,
    pub align: u32,
}
/// `MFT_OUTPUT_DATA_BUFFER`. What the decoder puts in it is ours.
#[repr(C)]
pub struct Output {
    stream: u32,
    sample: *mut c_void,
    status: u32,
    events: *mut c_void,
}
/// `MFT_REGISTER_TYPE_INFO`
#[repr(C)]
struct Kind {
    major: Guid,
    sub: Guid,
}

/// A place for what is made or found, which is ours then.
fn made<T>(
    make: impl FnOnce(&mut *mut c_void) -> i32,
    take: unsafe fn(i32, *mut c_void) -> Result<T, Failed>,
) -> Result<T, Failed> {
    let mut there = null_mut();
    let said = make(&mut there);
    // SAFETY: each caller asks for the kind that it takes.
    unsafe { take(said, there) }
}

/// Values under names. The tables of all these kinds begin with the same functions, in the same places.
pub trait Noted {
    fn it(&self) -> &Object;

    fn number(&self, name: &Guid) -> Result<u32, Failed> {
        type Get = unsafe extern "system" fn(*mut c_void, *const Guid, *mut u32) -> i32;
        let mut value = 0;
        // SAFETY: at this place of the table stands a function with this signature; and a place for the answer.
        check(unsafe {
            let get = std::mem::transmute::<*const c_void, Get>(self.it().function(7));
            get(self.it().raw(), name, &mut value)
        })?;
        Ok(value)
    }
    fn long(&self, name: &Guid) -> Result<u64, Failed> {
        type Get = unsafe extern "system" fn(*mut c_void, *const Guid, *mut u64) -> i32;
        let mut value = 0;
        // SAFETY: as above.
        check(unsafe {
            let get = std::mem::transmute::<*const c_void, Get>(self.it().function(8));
            get(self.it().raw(), name, &mut value)
        })?;
        Ok(value)
    }
    fn id(&self, name: &Guid) -> Result<Guid, Failed> {
        type Get = unsafe extern "system" fn(*mut c_void, *const Guid, *mut Guid) -> i32;
        let mut value = Guid::new(0);
        // SAFETY: as above.
        check(unsafe {
            let get = std::mem::transmute::<*const c_void, Get>(self.it().function(10));
            get(self.it().raw(), name, &mut value)
        })?;
        Ok(value)
    }
    fn text(&self, name: &Guid) -> Option<String> {
        type Get =
            unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut u16, *mut u32) -> i32;
        let (mut text, mut long) = (null_mut(), 0);
        // SAFETY: as above. The text is as long as it says, and ours to give back.
        unsafe {
            let get = std::mem::transmute::<*const c_void, Get>(self.it().function(13));
            check(get(self.it().raw(), name, &mut text, &mut long)).ok()?;
            if text.is_null() {
                return None;
            }
            let its = std::slice::from_raw_parts(text, long as usize);
            let its = String::from_utf16(its).ok();
            system::CoTaskMemFree(text.cast());
            its
        }
    }
    /// As many bytes, or none.
    fn bytes<const LONG: usize>(&self, name: &Guid) -> Option<[u8; LONG]> {
        type Get =
            unsafe extern "system" fn(*mut c_void, *const Guid, *mut u8, u32, *mut u32) -> i32;
        let (mut bytes, mut long) = ([0; LONG], 0);
        // SAFETY: as above, and it is told how many bytes there is room for.
        let said = unsafe {
            let get = std::mem::transmute::<*const c_void, Get>(self.it().function(15));
            let to = bytes.as_mut_ptr();
            get(self.it().raw(), name, to, LONG as u32, &mut long)
        };
        (said >= 0 && long as usize >= LONG).then_some(bytes)
    }
    fn set_number(&self, name: &Guid, value: u32) -> Result<(), Failed> {
        type Set = unsafe extern "system" fn(*mut c_void, *const Guid, u32) -> i32;
        // SAFETY: as above.
        check(unsafe {
            let set = std::mem::transmute::<*const c_void, Set>(self.it().function(21));
            set(self.it().raw(), name, value)
        })
    }
    fn set_long(&self, name: &Guid, value: u64) -> Result<(), Failed> {
        type Set = unsafe extern "system" fn(*mut c_void, *const Guid, u64) -> i32;
        // SAFETY: as above.
        check(unsafe {
            let set = std::mem::transmute::<*const c_void, Set>(self.it().function(22));
            set(self.it().raw(), name, value)
        })
    }
    fn set_id(&self, name: &Guid, value: &Guid) -> Result<(), Failed> {
        type Set = unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid) -> i32;
        // SAFETY: as above.
        check(unsafe {
            let set = std::mem::transmute::<*const c_void, Set>(self.it().function(24));
            set(self.it().raw(), name, value)
        })
    }
    fn set_bytes(&self, name: &Guid, value: &[u8]) -> Result<(), Failed> {
        type Set = unsafe extern "system" fn(*mut c_void, *const Guid, *const u8, u32) -> i32;
        // SAFETY: as above, and as many bytes as it is told, which are copied.
        check(unsafe {
            let set = std::mem::transmute::<*const c_void, Set>(self.it().function(26));
            set(self.it().raw(), name, value.as_ptr(), value.len() as u32)
        })
    }
}
macro_rules! noted {
    ($($kind:ident)*) => { $(
        impl Noted for $kind {
            fn it(&self) -> &Object {
                self.object()
            }
        }
    )* };
}
noted!(Maker Notes MediaType Sample);

impl Maker {
    pub fn transform(&self) -> Result<Transform, Failed> {
        // SAFETY: a place for what is made.
        made(
            |there| unsafe { self.make(&Transform::ID, there) },
            Transform::made,
        )
    }
    /// Lets go of what it made: the next one is a new one.
    pub fn let_go(&self) {
        // SAFETY: a plain call. (It fails where nothing was made.)
        unsafe { self.shut() };
    }
}
impl Transform {
    pub fn all_notes(&self) -> Option<Notes> {
        // SAFETY: a place for what is found.
        made(|there| unsafe { self.notes(there) }, Notes::made).ok()
    }
    pub fn notes_of_output(&self) -> Option<Notes> {
        // SAFETY: as above.
        made(|there| unsafe { self.output_notes(0, there) }, Notes::made).ok()
    }
    pub fn tell(&self, what: u32) -> Result<(), Failed> {
        // SAFETY: a message that has nothing with it.
        check(unsafe { self.message(what, 0) })
    }
    /// Decodes on the graphics behind a manager, or not any more.
    pub fn go_to(&self, manager: Option<&Manager>) -> Result<(), Failed> {
        let manager = manager.map_or(0, |its| its.raw() as usize);
        // SAFETY: a manager that is held; whoever wants to keep it says so.
        check(unsafe { self.message(MFT_MESSAGE_SET_D3D_MANAGER, manager) })
    }
    pub fn takes(&self, its: &MediaType) -> Result<(), Failed> {
        // SAFETY: a type that is held.
        check(unsafe { self.input_type(0, its.raw(), 0) })
    }
    pub fn gives(&self, its: &MediaType) -> Result<(), Failed> {
        // SAFETY: as above.
        check(unsafe { self.output_type(0, its.raw(), 0) })
    }
    /// What it could give, the best first.
    pub fn offers(&self) -> impl Iterator<Item = MediaType> + '_ {
        (0..64).map_while(|which| {
            // SAFETY: a place for what is found.
            made(
                |there| unsafe { self.output_offer(0, which, there) },
                MediaType::made,
            )
            .ok()
        })
    }
    pub fn gives_now(&self) -> Result<MediaType, Failed> {
        // SAFETY: as above.
        made(
            |there| unsafe { self.output_now(0, there) },
            MediaType::made,
        )
    }
    pub fn info(&self) -> Result<OutputInfo, Failed> {
        let mut info = OutputInfo::default();
        // SAFETY: a place for the answer.
        check(unsafe { self.output_info(0, &mut info) })?;
        Ok(info)
    }
    pub fn feed(&self, sample: &Sample) -> Result<(), Failed> {
        // SAFETY: a sample that is held.
        check(unsafe { self.input(0, sample.raw(), 0) })
    }
    /// The next picture, in `to` if the transform has no room of its own.
    pub fn next(&self, to: Option<Sample>) -> Result<Option<Sample>, Failed> {
        let ours = to.as_ref().map_or(null_mut(), Sample::raw);
        let mut output = Output {
            stream: 0,
            sample: ours,
            status: 0,
            events: null_mut(),
        };
        let mut status = 0;
        // SAFETY: one output for the one stream; a sample of ours that is held. What it puts there is ours to give
        // back, whatever it says.
        unsafe {
            let said = self.output(0, 1, &mut output, &mut status);
            drop(Object::made(0, output.events));
            let its = match output.sample == ours {
                true => to,
                false => Sample::made(0, output.sample).ok(),
            };
            check(said).map(|()| its)
        }
    }
}
impl Sample {
    /// When it is shown, in tenths of a microsecond.
    pub fn at(&self) -> Option<i64> {
        let mut at = 0;
        // SAFETY: a place for the answer.
        check(unsafe { self.time(&mut at) }).ok().map(|()| at)
    }
    /// The buffer, if it has just one.
    pub fn only(&self) -> Option<Buffer> {
        let mut many = 0;
        // SAFETY: places for the answers.
        unsafe {
            check(self.many(&mut many)).ok().filter(|()| many == 1)?;
            made(|there| self.buffer(0, there), Buffer::made).ok()
        }
    }
    /// The same, or a copy of all of them in one.
    pub fn whole(&self) -> Result<Buffer, Failed> {
        match self.only() {
            Some(buffer) => Ok(buffer),
            // SAFETY: a place for what is made.
            None => made(|there| unsafe { self.in_one(there) }, Buffer::made),
        }
    }
    pub fn hold(&self, buffer: &Buffer) -> Result<(), Failed> {
        // SAFETY: a buffer, which it holds as well from here on.
        check(unsafe { self.add(buffer.raw()) })
    }
}
impl Buffer {
    /// The picture of the graphics that it is, and which one of a row of them.
    pub fn on_chip(&self) -> Option<(Texture, u32)> {
        let its = OnChip::from(self.object()).ok()?;
        // SAFETY: places for the answers.
        unsafe {
            let texture = made(|there| its.resource(&Texture::ID, there), Texture::made).ok()?;
            let mut which = 0;
            check(its.part(&mut which)).ok()?;
            Some((texture, which))
        }
    }
}
impl Manager {
    pub fn serve(&self, device: &Device, token: u32) -> Result<(), Failed> {
        // SAFETY: a device, which it holds as well from here on.
        check(unsafe { self.reset(device.raw(), token) })
    }
}
impl Events {
    /// What happened: its kind, or what went wrong. None if nothing did, by the error that says so.
    pub fn take(&self) -> Result<Result<u32, Failed>, Failed> {
        // SAFETY: a place for what is found.
        let event = made(
            |there| unsafe { self.next(MF_EVENT_FLAG_NO_WAIT, there) },
            Event::made,
        )?;
        let (mut kind, mut status) = (0, 0);
        // SAFETY: places for the answers.
        unsafe {
            check(event.kind(&mut kind))?;
            // (One that does not say how it went went well.)
            if event.status(&mut status) >= 0 {
                if let Err(why) = check(status) {
                    return Ok(Err(why));
                }
            }
        }
        Ok(Ok(kind))
    }
}

type Make = unsafe extern "system" fn(*mut *mut c_void) -> i32;
type MakeBuffer = unsafe extern "system" fn(u32, *mut *mut c_void) -> i32;
type List = unsafe extern "system" fn(
    Guid,
    u32,
    *const Kind,
    *const Kind,
    *mut *mut *mut c_void,
    *mut u32,
) -> i32;
type MakeManager = unsafe extern "system" fn(*mut u32, *mut *mut c_void) -> i32;

/// What `mfplat.dll` does for us. Loaded when a film needs it: some Windows come without.
pub struct Platform {
    media_type: Make,
    sample: Make,
    buffer: MakeBuffer,
    list: List,
    /// (From Windows 8 on; without it films are decoded on the processor.)
    manager: Option<MakeManager>,
}
impl Platform {
    pub fn open() -> Result<Self, String> {
        type Start = unsafe extern "system" fn(u32, u32) -> i32;
        /// `MF_VERSION` (`MF_SDK_VERSION << 16 | MF_API_VERSION`).
        const VERSION: u32 = 0x0002_0070;
        /// `MFSTARTUP_LITE`: without what it has for networks.
        const LITE: u32 = 1;
        // SAFETY: the system's own, with the signatures of `<mfapi.h>`. (It is never shut down: decoders may live on
        // any thread until the end.)
        unsafe {
            let library = Library::open("mfplat.dll")?;
            let start: Start = library.get("MFStartup")?;
            let its = Self {
                media_type: library.get("MFCreateMediaType")?,
                sample: library.get("MFCreateSample")?,
                buffer: library.get("MFCreateMemoryBuffer")?,
                list: library.get("MFTEnumEx")?,
                manager: library.get("MFCreateDXGIDeviceManager").ok(),
            };
            check(start(VERSION, LITE)).map_err(|why| format!("MFStartup: {why}"))?;
            Ok(its)
        }
    }
    pub fn new_type(&self) -> Result<MediaType, Failed> {
        // SAFETY: a place for what is made; and so in all of these.
        made(|there| unsafe { (self.media_type)(there) }, MediaType::made)
    }
    pub fn new_sample(&self) -> Result<Sample, Failed> {
        // SAFETY: as above.
        made(|there| unsafe { (self.sample)(there) }, Sample::made)
    }
    pub fn new_buffer(&self, long: u32) -> Result<Buffer, Failed> {
        // SAFETY: as above.
        made(
            |there| unsafe { (self.buffer)(long.max(1), there) },
            Buffer::made,
        )
    }
    /// A manager for a device; none before Windows 8.
    pub fn new_manager(&self, device: &Device) -> Option<Result<Manager, Failed>> {
        let make = self.manager?;
        let mut token = 0;
        // SAFETY: as above.
        let manager = made(|there| unsafe { make(&mut token, there) }, Manager::made);
        Some(manager.and_then(|manager| manager.serve(device, token).map(|()| manager)))
    }
    /// The decoders of films that take one kind of stream, the best first.
    pub fn decoders(&self, sub: &Guid, how: u32) -> Result<Vec<Maker>, Failed> {
        let input = Kind {
            major: MFMediaType_Video,
            sub: *sub,
        };
        let (mut list, mut many) = (null_mut(), 0);
        // SAFETY: places for the answer: a list of so many, each of them ours, and so is the list.
        unsafe {
            let category = MFT_CATEGORY_VIDEO_DECODER;
            check((self.list)(
                category,
                how,
                &input,
                null(),
                &mut list,
                &mut many,
            ))?;
            if list.is_null() {
                return Ok(Vec::new());
            }
            let its = std::slice::from_raw_parts(list, many as usize);
            let its = its.iter().filter_map(|one| Maker::made(0, *one).ok());
            let its = its.collect();
            system::CoTaskMemFree(list.cast());
            Ok(its)
        }
    }
}

/// Numbers and names, as the system calls them.
#[allow(non_upper_case_globals)]
mod names {
    use veylo_base::com::{Failed, Guid};

    macro_rules! names {
        ($($name:ident = $id:literal;)*) => { $( pub const $name: Guid = Guid::new($id); )* };
    }
    names! {
        MFMediaType_Video = 0x73646976_0000_0010_8000_00aa00389b71;
        MFVideoFormat_H264 = 0x34363248_0000_0010_8000_00aa00389b71;
        MFVideoFormat_HEVC = 0x43564548_0000_0010_8000_00aa00389b71;
        MFVideoFormat_VP90 = 0x30395056_0000_0010_8000_00aa00389b71;
        MFVideoFormat_AV1 = 0x31305641_0000_0010_8000_00aa00389b71;
        MFVideoFormat_NV12 = 0x3231564e_0000_0010_8000_00aa00389b71;
        MFVideoFormat_P010 = 0x30313050_0000_0010_8000_00aa00389b71;
        MFVideoFormat_I420 = 0x30323449_0000_0010_8000_00aa00389b71;
        MFVideoFormat_IYUV = 0x56555949_0000_0010_8000_00aa00389b71;
        MFSampleExtension_CleanPoint = 0x9cdf01d8_a0f0_43ba_b077_eaa06cbd728a;
        MFSampleExtension_Discontinuity = 0x9cdf01d9_a0f0_43ba_b077_eaa06cbd728a;
        MFT_CATEGORY_VIDEO_DECODER = 0xd6c02d4b_6833_45b4_971a_05a4b04bab91;
        MFT_FRIENDLY_NAME_Attribute = 0x314ffbae_5b41_4c95_9c19_4e7d586face3;
        MF_TRANSFORM_ASYNC = 0xf81a699a_649a_497d_8c73_29f8fed6ad7a;
        MF_TRANSFORM_ASYNC_UNLOCK = 0xe5666d6b_3422_4eb6_a421_da7db1f8e207;
        MF_SA_D3D11_AWARE = 0x206b4fc8_fcf9_4c51_afe3_9764369e33a0;
        MF_SA_D3D11_BINDFLAGS = 0xeacf97ad_065c_4408_bee3_fdcbfd128be2;
        MF_SA_D3D11_SHARED_WITHOUT_MUTEX = 0x39dbd44d_2e44_4931_a4c8_352d3dc42115;
        MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT = 0x851745d5_c3d6_476d_9527_498ef2d10d18;
        MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT_PROGRESSIVE = 0x0f5523a5_1cb2_47c5_a550_2eeb84b4d14a;
        MF_MT_MAJOR_TYPE = 0x48eba18e_f8c9_4687_bf11_0a74c9f96a8f;
        MF_MT_SUBTYPE = 0xf7e34c9a_42e8_4714_b74b_cb29d72c35e5;
        MF_MT_FRAME_SIZE = 0x1652c33d_d6b2_4012_b834_72030849a37d;
        MF_MT_FRAME_RATE = 0xc459a2e8_3d2c_4e44_b132_fee5156c7bb0;
        MF_MT_INTERLACE_MODE = 0xe2724bb8_e676_4806_b4b2_a8d6efb44ccd;
        MF_MT_MPEG_SEQUENCE_HEADER = 0x3c036de7_3ad0_4c9e_9216_ee6d6ac21cb3;
        MF_MT_DEFAULT_STRIDE = 0x644b4e48_1e02_4516_b0eb_c01ca9d49ac6;
        MF_MT_MINIMUM_DISPLAY_APERTURE = 0xd7388766_18fe_48c6_a177_ee894867c8c4;
        MF_MT_PIXEL_ASPECT_RATIO = 0xc6376a1e_8d0a_4027_be45_6d9a0ad39bb6;
        MF_MT_YUV_MATRIX = 0x3e23d450_2c75_4d25_a00e_b91670d12327;
        MF_MT_TRANSFER_FUNCTION = 0x5fb0fce9_be5c_4935_a811_ec838f8eed93;
        MF_MT_VIDEO_NOMINAL_RANGE = 0xc21b8ee5_b956_4071_8daf_325edf5cab11;
        MF_MT_MAX_LUMINANCE_LEVEL = 0x50253128_c110_4de4_98ae_46a324fae6da;
        MF_MT_MAX_FRAME_AVERAGE_LUMINANCE_LEVEL = 0x58d4bf57_6f52_4733_a195_a9e29ecf9e27;
        MF_MT_MAX_MASTERING_LUMINANCE = 0xd6c6b997_272f_4ca1_8d00_8042111a0ff6;
        MF_MT_MIN_MASTERING_LUMINANCE = 0x839a4460_4e7e_4b4f_ae79_cc08905c7b27;
        // What a graphics chip decodes, for `VideoDevice`.
        D3D11_DECODER_PROFILE_H264_VLD_NOFGT = 0x1b81be68_a0c7_11d3_b984_00c04f2e73c5;
        D3D11_DECODER_PROFILE_HEVC_VLD_MAIN = 0x5b11d51b_2f4c_4452_bcc3_09f2a1160cc0;
        D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10 = 0x107af0e0_ef1a_4d19_aba8_67a163073d13;
        D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0 = 0x463707f8_a1d0_4585_876d_83aa6d60b89e;
        D3D11_DECODER_PROFILE_VP9_VLD_10BIT_PROFILE2 = 0xa4c749ef_6ecf_48aa_8448_50a7a1165ff7;
        D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0 = 0xb8be4ccb_cf53_46ba_8d59_d6b8a6da5d2a;
    }
    pub const MFT_ENUM_FLAG_SYNCMFT: u32 = 1;
    pub const MFT_ENUM_FLAG_ASYNCMFT: u32 = 2;
    pub const MFT_ENUM_FLAG_HARDWARE: u32 = 4;
    pub const MFT_ENUM_FLAG_SORTANDFILTER: u32 = 64;
    pub const MFT_MESSAGE_COMMAND_FLUSH: u32 = 0;
    pub const MFT_MESSAGE_COMMAND_DRAIN: u32 = 1;
    pub const MFT_MESSAGE_SET_D3D_MANAGER: u32 = 2;
    pub const MFT_MESSAGE_NOTIFY_BEGIN_STREAMING: u32 = 0x1000_0000;
    pub const MFT_MESSAGE_NOTIFY_END_STREAMING: u32 = 0x1000_0001;
    pub const MFT_MESSAGE_NOTIFY_START_OF_STREAM: u32 = 0x1000_0003;
    pub const MFT_OUTPUT_STREAM_PROVIDES_SAMPLES: u32 = 0x100;
    pub const MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES: u32 = 0x200;
    pub const MFVideoInterlace_Progressive: u32 = 2;
    pub const MF_EVENT_FLAG_NO_WAIT: u32 = 1;
    pub const METransformNeedInput: u32 = 601;
    pub const METransformHaveOutput: u32 = 602;
    pub const METransformDrainComplete: u32 = 603;
    pub const MF2DBuffer_LockFlags_Read: u32 = 1;

    const fn failed(number: u32) -> Failed {
        Failed(number.cast_signed())
    }
    pub const E_UNEXPECTED: Failed = failed(0x8000_ffff);
    pub const MF_E_NOTACCEPTING: Failed = failed(0xc00d_36b5);
    pub const MF_E_NO_EVENTS_AVAILABLE: Failed = failed(0xc00d_3e80);
    pub const MF_E_SAMPLEALLOCATOR_EMPTY: Failed = failed(0xc00d_4a3e);
    pub const MF_E_TRANSFORM_TYPE_NOT_SET: Failed = failed(0xc00d_6d60);
    pub const MF_E_TRANSFORM_STREAM_CHANGE: Failed = failed(0xc00d_6d61);
    pub const MF_E_TRANSFORM_NEED_MORE_INPUT: Failed = failed(0xc00d_6d72);
    pub const MF_E_DXGI_DEVICE_NOT_INITIALIZED: Failed = failed(0x8004_1000);
    pub const MF_E_DXGI_NEW_VIDEO_DEVICE: Failed = failed(0x8004_1001);
}
pub use names::*;

#[cfg(test)]
mod tests {
    use super::*;

    /// (A Windows without its media features has none of this.)
    fn platform() -> Option<Platform> {
        // SAFETY: a plain call for this thread.
        unsafe { system::CoInitializeEx(null_mut(), 0) };
        Platform::open().ok()
    }

    #[test]
    fn what_is_noted_is_read_again() {
        let Some(platform) = platform() else { return };
        let its = platform.new_type().unwrap();
        its.set_id(&MF_MT_SUBTYPE, &MFVideoFormat_HEVC).unwrap();
        its.set_long(&MF_MT_FRAME_SIZE, 3840 << 32 | 2160).unwrap();
        its.set_number(&MF_MT_INTERLACE_MODE, 2).unwrap();
        its.set_bytes(&MF_MT_MINIMUM_DISPLAY_APERTURE, &[7; 16])
            .unwrap();
        assert_eq!(its.id(&MF_MT_SUBTYPE), Ok(MFVideoFormat_HEVC));
        assert_eq!(its.long(&MF_MT_FRAME_SIZE), Ok(3840 << 32 | 2160));
        assert_eq!(its.number(&MF_MT_INTERLACE_MODE), Ok(2));
        assert_eq!(
            its.bytes::<16>(&MF_MT_MINIMUM_DISPLAY_APERTURE),
            Some([7; 16])
        );
        assert_eq!(its.bytes::<8>(&MF_MT_MINIMUM_DISPLAY_APERTURE), None);
        // Of another kind, or not there at all.
        assert!(its.long(&MF_MT_INTERLACE_MODE).is_err());
        assert!(its.number(&MF_MT_YUV_MATRIX).is_err());
    }
    #[test]
    fn a_packet_holds_what_was_put_in_it() {
        let Some(platform) = platform() else { return };
        let (sample, buffer) = (
            platform.new_sample().unwrap(),
            platform.new_buffer(5).unwrap(),
        );
        assert_eq!(sample.at(), None);
        assert!(sample.only().is_none());
        // SAFETY: five bytes, between a lock and its end.
        unsafe {
            let mut there = null_mut();
            check(buffer.lock(&mut there, null_mut(), null_mut())).unwrap();
            there.copy_from(b"veylo".as_ptr(), 5);
            buffer.unlock();
            check(buffer.set_length(5)).unwrap();
            check(sample.set_time(-7)).unwrap();
        }
        sample.hold(&buffer).unwrap();
        drop(buffer);
        assert_eq!(sample.at(), Some(-7));
        let whole = sample.only().unwrap();
        assert!(whole.on_chip().is_none());
        // SAFETY: as many bytes as it says.
        unsafe {
            let (mut there, mut long) = (null_mut(), 0);
            check(whole.lock(&mut there, null_mut(), &mut long)).unwrap();
            let its = std::slice::from_raw_parts(there, long as usize);
            assert_eq!(its, b"veylo");
            whole.unlock();
        }
    }
    /// A picture of the graphics goes through Media Foundation as itself, and not as its points.
    #[test]
    fn a_picture_of_the_graphics_is_found_in_its_buffer() {
        use veylo_base::graphics::{TextureLook, FOR_LOOKING, RGBA8};
        type Wrap =
            unsafe extern "system" fn(*const Guid, *mut c_void, u32, i32, *mut *mut c_void) -> i32;
        let Some(platform) = platform() else { return };
        let (device, context) = Device::open(None, Device::PROCESSOR, 0).unwrap();
        assert!(platform.new_manager(&device).unwrap().is_ok());
        let look = |layers| TextureLook {
            wide: 16,
            high: 8,
            levels: 1,
            layers,
            format: RGBA8,
            samples: 1,
            quality: 0,
            usage: 0,
            bind: FOR_LOOKING,
            reach: 0,
            more: 0,
        };
        let row = device.new_texture(&look(3)).unwrap();
        // SAFETY: the system's own, with the signature of `<mfapi.h>`; what is made is ours.
        let buffer = unsafe {
            let wrap = Library::open("mfplat.dll").unwrap();
            let wrap: Wrap = wrap.get("MFCreateDXGISurfaceBuffer").unwrap();
            made(
                |there| wrap(&Texture::ID, row.raw(), 2, 0, there),
                Buffer::made,
            )
            .unwrap()
        };
        let sample = platform.new_sample().unwrap();
        sample.hold(&buffer).unwrap();
        let (found, which) = sample.only().unwrap().on_chip().unwrap();
        assert_eq!((found.raw(), which), (row.raw(), 2));
        let alone = device.new_texture(&look(1)).unwrap();
        // SAFETY: pictures of the same size and kind.
        unsafe { context.copy_part(alone.raw(), 0, 0, 0, 0, found.raw(), which, null()) };
        let views = [(&row, 2), (&alone, 0)].map(|(of, first)| {
            let look = veylo_base::graphics::ViewLook {
                format: RGBA8,
                kind: 5,
                first_level: 0,
                levels: 1,
                first,
                many: 1,
            };
            device.new_view(of, Some(&look)).is_ok()
        });
        assert_eq!(views, [true; 2]);
        assert_eq!(device.works(), Ok(()));
    }
    /// Microsoft's own decoder of H.264 is in every Windows that has media features.
    #[test]
    fn a_decoder_is_found_and_says_what_it_gives() {
        let Some(platform) = platform() else { return };
        let how = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
        let found = platform.decoders(&MFVideoFormat_H264, how).unwrap();
        let Some(maker) = found.first() else { return };
        let name = maker.text(&MFT_FRIENDLY_NAME_Attribute).unwrap();
        assert!(!name.is_empty() && !name.contains('\0'), "{name:?}");
        let decoder = maker.transform().unwrap();
        let input = platform.new_type().unwrap();
        input.set_id(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
        input.set_id(&MF_MT_SUBTYPE, &MFVideoFormat_H264).unwrap();
        input.set_long(&MF_MT_FRAME_SIZE, 640 << 32 | 360).unwrap();
        decoder.takes(&input).unwrap();
        let kinds: Vec<_> = decoder
            .offers()
            .filter_map(|its| its.id(&MF_MT_SUBTYPE).ok())
            .collect();
        assert!(kinds.contains(&MFVideoFormat_NV12), "{kinds:?}");
        let its = decoder.offers().next().unwrap();
        decoder.gives(&its).unwrap();
        assert!(decoder.info().unwrap().long >= 640 * 360 * 3 / 2);
        // Without a packet there is no picture.
        let room = platform.new_sample().unwrap();
        let buffer = platform.new_buffer(decoder.info().unwrap().long).unwrap();
        room.hold(&buffer).unwrap();
        let next = decoder.next(Some(room)).map(|picture| picture.is_some());
        assert_eq!(next, Err(MF_E_TRANSFORM_NEED_MORE_INPUT));
        maker.let_go();
    }
}
