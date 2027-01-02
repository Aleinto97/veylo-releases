//! OpenGL (ES 3, or 3.3 and later) as far as an interface needs it.

use std::ffi::{c_char, c_void, CStr};

/// Finds a function by its name in the context that is current.
pub type Find<'a> = &'a dyn Fn(&CStr) -> *const c_void;

macro_rules! functions {
    ($($(#[$doc:meta])* $field:ident = $name:literal ($($arg:ident: $of:ty),*) $(-> $out:ty)?;)+) => {
        /// The functions of a context. Each is to be called where that is current.
        #[allow(clippy::type_complexity)]
        struct Functions {
            $($field: unsafe extern "system" fn($($of),*) $(-> $out)?,)+
        }
        impl Functions {
            /// # Safety
            /// What is found has to be what it is called.
            unsafe fn find(find: Find) -> Result<Self, String> {
                Ok(Self {
                    $($field: {
                        let found = find($name);
                        if found.is_null() {
                            return Err(format!("no {}", $name.to_string_lossy()));
                        }
                        // SAFETY: a function of this name has this signature (OpenGL's registry).
                        unsafe {
                            std::mem::transmute::<
                                *const c_void,
                                unsafe extern "system" fn($($of),*) $(-> $out)?,
                            >(found)
                        }
                    },)+
                })
            }
        }
        impl Gl {
            $(
                $(#[$doc])*
                /// # Safety
                /// The context is current, and what is handed over is what OpenGL expects there.
                #[inline]
                #[allow(clippy::too_many_arguments)]
                pub unsafe fn $field(&self, $($arg: $of),*) $(-> $out)? {
                    // SAFETY: the caller's.
                    unsafe { (self.functions.$field)($($arg),*) }
                }
            )+
        }
    };
}
functions! {
    active_texture = c"glActiveTexture"(unit: u32);
    attach_shader = c"glAttachShader"(program: u32, shader: u32);
    bind_attribute = c"glBindAttribLocation"(program: u32, at: u32, name: *const c_char);
    bind_buffer = c"glBindBuffer"(what: u32, buffer: u32);
    bind_framebuffer = c"glBindFramebuffer"(what: u32, framebuffer: u32);
    bind_texture = c"glBindTexture"(what: u32, texture: u32);
    bind_vertex_array = c"glBindVertexArray"(array: u32);
    blend_equation = c"glBlendEquationSeparate"(color: u32, alpha: u32);
    blend_function = c"glBlendFuncSeparate"(from: u32, to: u32, from_alpha: u32, to_alpha: u32);
    buffer_data = c"glBufferData"(what: u32, size: isize, data: *const c_void, how: u32);
    clear = c"glClear"(what: u32);
    clear_color = c"glClearColor"(r: f32, g: f32, b: f32, a: f32);
    color_mask = c"glColorMask"(r: u8, g: u8, b: u8, a: u8);
    compile_shader = c"glCompileShader"(shader: u32);
    create_program = c"glCreateProgram"() -> u32;
    create_shader = c"glCreateShader"(kind: u32) -> u32;
    delete_buffers = c"glDeleteBuffers"(many: i32, buffers: *const u32);
    delete_program = c"glDeleteProgram"(program: u32);
    delete_shader = c"glDeleteShader"(shader: u32);
    delete_textures = c"glDeleteTextures"(many: i32, textures: *const u32);
    delete_vertex_arrays = c"glDeleteVertexArrays"(many: i32, arrays: *const u32);
    disable = c"glDisable"(what: u32);
    draw_elements = c"glDrawElements"(what: u32, many: i32, kind: u32, from: *const c_void);
    enable = c"glEnable"(what: u32);
    enable_attribute = c"glEnableVertexAttribArray"(at: u32);
    generate_mipmap = c"glGenerateMipmap"(what: u32);
    get_buffers = c"glGenBuffers"(many: i32, buffers: *mut u32);
    get_error = c"glGetError"() -> u32;
    get_integer = c"glGetIntegerv"(what: u32, into: *mut i32);
    get_program = c"glGetProgramiv"(program: u32, what: u32, into: *mut i32);
    get_program_log = c"glGetProgramInfoLog"(program: u32, size: i32, long: *mut i32, into: *mut c_char);
    get_shader = c"glGetShaderiv"(shader: u32, what: u32, into: *mut i32);
    get_shader_log = c"glGetShaderInfoLog"(shader: u32, size: i32, long: *mut i32, into: *mut c_char);
    get_string = c"glGetString"(what: u32) -> *const u8;
    get_textures = c"glGenTextures"(many: i32, textures: *mut u32);
    get_uniform = c"glGetUniformLocation"(program: u32, name: *const c_char) -> i32;
    get_vertex_arrays = c"glGenVertexArrays"(many: i32, arrays: *mut u32);
    link_program = c"glLinkProgram"(program: u32);
    pixel_store = c"glPixelStorei"(what: u32, value: i32);
    read_pixels = c"glReadPixels"(x: i32, y: i32, wide: i32, high: i32, format: u32, kind: u32, into: *mut c_void);
    scissor = c"glScissor"(x: i32, y: i32, wide: i32, high: i32);
    shader_source = c"glShaderSource"(shader: u32, many: i32, texts: *const *const c_char, long: *const i32);
    texture_image = c"glTexImage2D"(
        what: u32, level: i32, inside: i32, wide: i32, high: i32, border: i32, format: u32, kind: u32, from: *const c_void
    );
    texture_parameter = c"glTexParameteri"(what: u32, which: u32, value: i32);
    texture_part = c"glTexSubImage2D"(
        what: u32, level: i32, x: i32, y: i32, wide: i32, high: i32, format: u32, kind: u32, from: *const c_void
    );
    uniform_1i = c"glUniform1i"(at: i32, value: i32);
    uniform_2f = c"glUniform2f"(at: i32, a: f32, b: f32);
    use_program = c"glUseProgram"(program: u32);
    vertex_attribute = c"glVertexAttribPointer"(
        at: u32, many: i32, kind: u32, is_normal: u8, stride: i32, from: *const c_void
    );
    viewport = c"glViewport"(x: i32, y: i32, wide: i32, high: i32);
}

/// Numbers of `gl.xml` that are used here.
pub mod is {
    pub const ARRAY_BUFFER: u32 = 0x8892;
    pub const BLEND: u32 = 0x0be2;
    pub const CLAMP_TO_EDGE: i32 = 0x812f;
    pub const COLOR_BUFFER_BIT: u32 = 0x4000;
    pub const COMPILE_STATUS: u32 = 0x8b81;
    pub const CULL_FACE: u32 = 0x0b44;
    pub const DEPTH_TEST: u32 = 0x0b71;
    pub const ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
    pub const FLOAT: u32 = 0x1406;
    pub const FRAGMENT_SHADER: u32 = 0x8b30;
    pub const FRAMEBUFFER: u32 = 0x8d40;
    pub const FRAMEBUFFER_SRGB: u32 = 0x8db9;
    pub const FUNC_ADD: u32 = 0x8006;
    pub const INFO_LOG_LENGTH: u32 = 0x8b84;
    pub const LINEAR: i32 = 0x2601;
    pub const LINEAR_MIPMAP_LINEAR: i32 = 0x2703;
    pub const LINEAR_MIPMAP_NEAREST: i32 = 0x2701;
    pub const LINK_STATUS: u32 = 0x8b82;
    pub const MAX_TEXTURE_SIZE: u32 = 0x0d33;
    pub const MIRRORED_REPEAT: i32 = 0x8370;
    pub const NEAREST: i32 = 0x2600;
    pub const NEAREST_MIPMAP_LINEAR: i32 = 0x2702;
    pub const NEAREST_MIPMAP_NEAREST: i32 = 0x2700;
    pub const ONE: u32 = 1;
    pub const ONE_MINUS_DST_ALPHA: u32 = 0x0305;
    pub const ONE_MINUS_SRC_ALPHA: u32 = 0x0303;
    pub const RENDERER: u32 = 0x1f01;
    pub const RED: u32 = 0x1903;
    pub const R8: i32 = 0x8229;
    pub const REPEAT: i32 = 0x2901;
    pub const RGBA: u32 = 0x1908;
    pub const RGBA8: i32 = 0x8058;
    pub const SCISSOR_TEST: u32 = 0x0c11;
    pub const STENCIL_TEST: u32 = 0x0b90;
    pub const STREAM_DRAW: u32 = 0x88e0;
    pub const TEXTURE0: u32 = 0x84c0;
    pub const TEXTURE_2D: u32 = 0x0de1;
    pub const TEXTURE_MAG_FILTER: u32 = 0x2800;
    pub const TEXTURE_MIN_FILTER: u32 = 0x2801;
    /// (And those of green, blue and alpha.)
    pub const TEXTURE_SWIZZLE_R: u32 = 0x8e42;
    pub const TEXTURE_WRAP_S: u32 = 0x2802;
    pub const TEXTURE_WRAP_T: u32 = 0x2803;
    pub const TRIANGLES: u32 = 0x0004;
    pub const UNPACK_ALIGNMENT: u32 = 0x0cf5;
    pub const UNSIGNED_BYTE: u32 = 0x1401;
    pub const UNSIGNED_INT: u32 = 0x1405;
    pub const VENDOR: u32 = 0x1f00;
    pub const VERSION: u32 = 0x1f02;
    pub const VERTEX_SHADER: u32 = 0x8b31;
}

/// OpenGL in a context, which has to be current whenever something is asked of it.
pub struct Gl {
    functions: Functions,
    is_es: bool,
}
impl Gl {
    /// # Safety
    /// A context is current, and `find` finds its functions.
    pub unsafe fn find(find: Find) -> Result<Self, String> {
        // SAFETY: the caller's.
        let functions = unsafe { Functions::find(find)? };
        let mut gl = Self {
            functions,
            is_es: false,
        };
        // SAFETY: the context is current.
        gl.is_es = unsafe { gl.text(is::VERSION) }.starts_with("OpenGL ES");
        Ok(gl)
    }
    /// The one for small devices, whose shaders are written a little differently.
    pub fn is_es(&self) -> bool {
        self.is_es
    }
    /// What it says of itself: who made it, what draws, which version it is.
    ///
    /// # Safety
    /// The context is current.
    pub unsafe fn text(&self, what: u32) -> String {
        // SAFETY: a text that ends with a zero and stays, or none.
        unsafe {
            let text = self.get_string(what);
            match text.is_null() {
                true => String::new(),
                false => CStr::from_ptr(text.cast()).to_string_lossy().into_owned(),
            }
        }
    }
    /// # Safety
    /// The context is current.
    pub unsafe fn integer(&self, what: u32) -> i32 {
        let mut value = 0;
        // SAFETY: a place for a number.
        unsafe { self.get_integer(what, &mut value) };
        value
    }
    /// A program of these two shaders, and what is wrong with them otherwise. `attributes`: their numbers are their
    /// places here.
    ///
    /// # Safety
    /// The context is current.
    pub unsafe fn program(
        &self,
        vertex: &str,
        fragment: &str,
        attributes: &[&CStr],
    ) -> Result<u32, String> {
        // SAFETY: each number is asked about where it was made; and every text says how long it is, or ends with a zero.
        unsafe {
            let program = self.create_program();
            let mut wrong = None;
            for (kind, text) in [(is::VERTEX_SHADER, vertex), (is::FRAGMENT_SHADER, fragment)] {
                let shader = self.create_shader(kind);
                self.shader_source(shader, 1, &text.as_ptr().cast(), &(text.len() as i32));
                self.compile_shader(shader);
                let mut is_fine = 0;
                self.get_shader(shader, is::COMPILE_STATUS, &mut is_fine);
                if is_fine == 0 {
                    wrong = Some(self.said(
                        |gl, what, into| gl.get_shader(shader, what, into),
                        |gl, size, long, into| gl.get_shader_log(shader, size, long, into),
                    ));
                }
                self.attach_shader(program, shader);
                // (It goes with the program.)
                self.delete_shader(shader);
            }
            for (at, name) in attributes.iter().enumerate() {
                self.bind_attribute(program, at as u32, name.as_ptr());
            }
            if wrong.is_none() {
                self.link_program(program);
                let mut is_fine = 0;
                self.get_program(program, is::LINK_STATUS, &mut is_fine);
                if is_fine == 0 {
                    wrong = Some(self.said(
                        |gl, what, into| gl.get_program(program, what, into),
                        |gl, size, long, into| gl.get_program_log(program, size, long, into),
                    ));
                }
            }
            match wrong {
                None => Ok(program),
                Some(why) => {
                    self.delete_program(program);
                    Err(why)
                }
            }
        }
    }
    /// What it says is wrong.
    fn said(
        &self,
        ask: impl Fn(&Self, u32, *mut i32),
        read: impl Fn(&Self, i32, *mut i32, *mut c_char),
    ) -> String {
        let mut long = 0;
        ask(self, is::INFO_LOG_LENGTH, &mut long);
        let mut text = vec![0_u8; long.clamp(1, 16 << 10) as usize];
        let mut written = 0;
        read(
            self,
            text.len() as i32,
            &mut written,
            text.as_mut_ptr().cast(),
        );
        text.truncate(written.max(0) as usize);
        let text = String::from_utf8_lossy(&text).trim().to_owned();
        if text.is_empty() {
            "it does not say why".to_owned()
        } else {
            text
        }
    }
    /// Every error there is by now, by its number.
    ///
    /// # Safety
    /// The context is current.
    pub unsafe fn errors(&self) -> Vec<u32> {
        // (A context that is lost says so for ever.)
        // SAFETY: the caller's.
        let next = || Some(unsafe { self.get_error() }).filter(|error| *error != 0);
        std::iter::from_fn(next).take(16).collect()
    }
}
