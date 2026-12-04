//! Turns a theme's WGSL background shader into D3D11 bytecode: naga parses
//! and validates it and writes HLSL, then `d3dcompiler_47` (which Discord
//! itself loads from System32) compiles that.

use std::{
   error::Error,
   ffi::{
      CString,
      c_void,
   },
   fmt::{
      self,
      Write as _,
   },
   sync::OnceLock,
};

use naga::{
   Binding,
   Module,
   ResourceBinding,
   Scalar,
   ShaderStage,
   TypeInner,
   VectorSize,
   back::hlsl,
   valid::{
      Capabilities,
      ValidationFlags,
      Validator,
   },
};
use phoenix_themes::ShaderSource;

use crate::gpui_theme::events::Signals;

/// What every background shader can read as `sunbird`, appended after the
/// theme's code so errors keep the theme's line numbers. Pixels match
/// `@builtin(position)`: physical, from the window's top left.
const PRELUDE: &str = "
struct Sunbird {
   resolution: vec2f,
   mouse: vec2f,
   time: f32,
   scale: f32,
   focused: f32,
   mouse_down: f32,
   message: f32,
   mention: f32,
   dm: f32,
   sent: f32,
   typing: f32,
   voice_changed: f32,
   in_voice: f32,
   messages: f32,
}
@group(0) @binding(0) var<uniform> sunbird: Sunbird;
@vertex
fn sunbird_fullscreen(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
   let uv = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
   return vec4f(uv * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0);
}
";

const VERTEX_ENTRY: &str = "sunbird_fullscreen";
/// Big enough for any hand-written effect, small enough that a broken theme
/// can't stall the compiler thread for long.
const MAX_SOURCE_BYTES: usize = 64 * 1024;

/// The `sunbird` uniform block, laid out as WGSL and HLSL both pack it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Uniforms {
   pub resolution: [f32; 2],
   pub mouse:      [f32; 2],
   pub time:       f32,
   pub scale:      f32,
   pub focused:    f32,
   pub mouse_down: f32,
   pub discord:    Signals,
}

/// Vertex and pixel shader bytecode for `ID3D11Device`.
pub struct Bytecode {
   pub vertex: Vec<u8>,
   pub pixel:  Vec<u8>,
}

/// The most operators a statement chains along one path of its expression.
/// naga, and FXC after it, recurse once for each, and naga only limits how
/// deep parentheses, braces and calls nest.
const MAX_OPERATORS: usize = 1024;
/// The most expressions the shader's constants may copy into it. naga copies
/// a constant's whole tree, shared parts again each time, wherever a function
/// uses it, so a few constants built from each other can ask for billions.
const MAX_CONST_COPIES: u64 = 1 << 18;

/// A word, number or punctuation byte of WGSL.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
   Word(&'a str),
   Number,
   Punct(u8),
}

/// Splits `code` into [`Token`]s, without its comments. Bytes past ASCII
/// count as word bytes, so names in other scripts stay whole.
fn tokens(code: &str) -> Vec<Token<'_>> {
   let bytes = code.as_bytes();
   let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || !byte.is_ascii();
   let mut out = Vec::new();
   let mut pos = 0;
   while let Some(&byte) = bytes.get(pos) {
      let start = pos;
      pos += 1;
      if byte == b'/' && bytes.get(pos) == Some(&b'/') {
         while bytes.get(pos).is_some_and(|&next| next != b'\n') {
            pos += 1;
         }
      } else if byte == b'/' && bytes.get(pos) == Some(&b'*') {
         // Block comments nest.
         let mut depth = 0_usize;
         pos -= 1;
         while pos < bytes.len() {
            if bytes[pos..].starts_with(b"/*") {
               depth += 1;
               pos += 2;
            } else if bytes[pos..].starts_with(b"*/") {
               depth -= 1;
               pos += 2;
               if depth == 0 {
                  break;
               }
            } else {
               pos += 1;
            }
         }
      } else if byte.is_ascii_digit()
         || (byte == b'.' && bytes.get(pos).is_some_and(u8::is_ascii_digit))
      {
         while let Some(&next) = bytes.get(pos) {
            let sign =
               matches!(next, b'+' | b'-') && matches!(bytes[pos - 1], b'e' | b'E' | b'p' | b'P');
            if !(word(next) || next == b'.' || sign) {
               break;
            }
            pos += 1;
         }
         out.push(Token::Number);
      } else if word(byte) {
         while bytes.get(pos).copied().is_some_and(word) {
            pos += 1;
         }
         out.push(Token::Word(&code[start..pos]));
      } else if !byte.is_ascii_whitespace() {
         out.push(Token::Punct(byte));
      }
   }
   out
}

/// Refuses what would make naga or FXC recurse or allocate without bound, which
/// ends the whole process where `catch_unwind` can't help.
fn bounded(code: &str) -> Result<(), String> {
   let tokens = tokens(code);
   // The operators counted on the way to this point of the expression, and
   // for each open bracket, that count when it opened and the most any of its
   // arguments reached.
   let mut chained = 0_usize;
   let mut open: Vec<(usize, usize)> = Vec::new();
   for token in &tokens {
      let Token::Punct(byte) = *token else {
         continue;
      };
      match byte {
         b';' | b'{' | b'}' => {
            chained = 0;
            open.clear();
         },
         b'(' | b'[' => open.push((chained, chained)),
         b',' => {
            if let Some((at, most)) = open.last_mut() {
               *most = (*most).max(chained);
               chained = *at;
            }
         },
         b')' | b']' => {
            if let Some((_, most)) = open.pop() {
               chained = chained.max(most);
            }
         },
         _ => {},
      }
      if matches!(
         byte,
         b'+'
            | b'-'
            | b'*'
            | b'/'
            | b'%'
            | b'&'
            | b'|'
            | b'^'
            | b'<'
            | b'>'
            | b'!'
            | b'~'
            | b'='
            | b'.'
            | b'['
      ) {
         chained += 1;
         if chained > MAX_OPERATORS {
            return Err(format!("a statement chains over {MAX_OPERATORS} operators"));
         }
      }
   }
   if const_copies(&tokens) > MAX_CONST_COPIES {
      return Err(format!(
         "its constants would copy into over {MAX_CONST_COPIES} expressions"
      ));
   }
   Ok(())
}

/// About how many expressions naga copies out of the `const`s in `tokens`:
/// each use of one costs its words and numbers, the `const`s it names
/// counted as their own cost.
fn const_copies(tokens: &[Token<'_>]) -> u64 {
   use std::collections::{
      HashMap,
      HashSet,
   };

   let cap = MAX_CONST_COPIES + 1;
   // Each initializer of each name, and where the names are declared.
   let mut inits: HashMap<&str, Vec<&[Token<'_>]>> = HashMap::new();
   let mut declared = HashSet::new();
   for (at, pair) in tokens.windows(2).enumerate() {
      let [Token::Word("const"), Token::Word(name)] = *pair else {
         continue;
      };
      let rest = &tokens[at + 2..];
      let end = rest
         .iter()
         .position(|token| *token == Token::Punct(b';'))
         .unwrap_or(rest.len());
      let init = rest[..end]
         .iter()
         .position(|token| *token == Token::Punct(b'='))
         .map_or(&[][..], |eq| &rest[eq + 1..end]);
      inits.entry(name).or_default().push(init);
      declared.insert(at + 1);
   }
   let mut cost: HashMap<&str, u64> = HashMap::new();
   let mut visiting = HashSet::new();
   for &name in inits.keys() {
      let mut stack = vec![(name, false)];
      while let Some((name, ready)) = stack.pop() {
         if cost.contains_key(name) {
            continue;
         }
         let names = inits[name]
            .iter()
            .flat_map(|init| init.iter())
            .filter_map(|token| {
               match *token {
                  Token::Word(word) if inits.contains_key(word) => Some(word),
                  _ => None,
               }
            });
         if ready {
            let one = |init: &&[Token<'_>]| {
               init.iter().fold(0_u64, |sum, token| {
                  let add = match *token {
                     Token::Word(word) => cost.get(word).copied().unwrap_or(1),
                     Token::Number => 1,
                     Token::Punct(_) => 0,
                  };
                  sum.saturating_add(add).min(cap)
               })
            };
            let most = inits[name].iter().map(one).max().unwrap_or(0);
            cost.insert(name, most);
            visiting.remove(name);
         } else if visiting.insert(name) {
            stack.push((name, true));
            // A cycle is naga's to refuse; it costs 1 here.
            stack.extend(
               names
                  .filter(|word| !visiting.contains(word))
                  .map(|word| (word, false)),
            );
         }
      }
   }
   tokens
      .iter()
      .enumerate()
      .filter(|(at, _)| !declared.contains(at))
      .fold(0_u64, |sum, (_, token)| {
         let add = match *token {
            Token::Word(word) => cost.get(word).copied().unwrap_or(0),
            _ => 0,
         };
         sum.saturating_add(add).min(cap)
      })
}

/// Why a theme's shader can't draw, at a line of the theme file when known.
#[derive(Debug, PartialEq, Eq)]
pub struct ShaderError {
   pub line:    Option<u32>,
   pub column:  Option<u32>,
   pub message: String,
}

impl ShaderError {
   fn plain(message: impl Into<String>) -> Self {
      Self {
         line:    None,
         column:  None,
         message: message.into(),
      }
   }
}

impl fmt::Display for ShaderError {
   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      match (self.line, self.column) {
         (Some(line), Some(column)) => write!(f, "line {line}, column {column}: {}", self.message),
         (Some(line), None) => write!(f, "line {line}: {}", self.message),
         _ => f.write_str(&self.message),
      }
   }
}

/// HLSL for one background shader, with the entry point names naga gave.
pub struct Hlsl {
   pub vertex:       String,
   pub vertex_entry: String,
   pub pixel:        String,
   pub pixel_entry:  String,
}

/// Parses, validates and translates `source` to HLSL for shader model 5.0.
pub fn translate(source: &ShaderSource) -> Result<Hlsl, ShaderError> {
   if source.code.len() > MAX_SOURCE_BYTES {
      return Err(ShaderError::plain(format!(
         "the shader is {} bytes, over the {MAX_SOURCE_BYTES} byte limit",
         source.code.len()
      )));
   }
   bounded(&source.code).map_err(ShaderError::plain)?;
   let full = format!("{}\n{PRELUDE}", source.code);
   let place = Placer::new(source);
   let module = naga::front::wgsl::parse_str(&full).map_err(|err| {
      let label = err
         .labels()
         .next()
         .map(|(_, label)| label)
         .filter(|label| !label.is_empty() && *label != err.message());
      let message = label.map_or_else(
         || err.message().to_owned(),
         |label| format!("{} ({label})", err.message()),
      );
      place.error(err.location(&full), message)
   })?;
   let info = Validator::new(ValidationFlags::all(), Capabilities::default())
      .validate(&module)
      .map_err(|err| {
         let mut message = err.as_inner().to_string();
         let mut cause = err.as_inner().source();
         while let Some(inner) = cause {
            message.push_str(": ");
            message.push_str(&inner.to_string());
            cause = inner.source();
         }
         if let Some((_, label)) = err.spans().next()
            && !label.is_empty()
         {
            let _ = write!(message, " ({label})");
         }
         place.error(err.location(&full), message)
      })?;
   let fragment = check_interface(&module)?;

   let options = hlsl::Options {
      shader_model: hlsl::ShaderModel::V5_0,
      ..hlsl::Options::default()
   };
   let write = |stage: ShaderStage, name: &str| -> Result<(String, String), ShaderError> {
      let pipeline = hlsl::PipelineOptions {
         entry_point: Some((stage, name.to_owned())),
      };
      let mut out = String::new();
      let reflection = hlsl::Writer::new(&mut out, &options, &pipeline)
         .write(
            &module,
            &info,
            hlsl::FragmentEntryPoint::new(&module, &fragment).as_ref(),
         )
         .map_err(|err| ShaderError::plain(format!("writing HLSL: {err}")))?;
      let entry = reflection
         .entry_point_names
         .into_iter()
         .next()
         .ok_or_else(|| ShaderError::plain("naga wrote no entry point"))?
         .map_err(|err| ShaderError::plain(format!("writing HLSL: {err}")))?;
      Ok((out, entry))
   };
   let (vertex, vertex_entry) = write(ShaderStage::Vertex, VERTEX_ENTRY)?;
   let (pixel, pixel_entry) = write(ShaderStage::Fragment, &fragment)?;
   Ok(Hlsl {
      vertex,
      vertex_entry,
      pixel,
      pixel_entry,
   })
}

/// Checks that the theme gives exactly one `@fragment` entry point reading
/// only builtins and returning one color, and binds nothing but `sunbird`.
/// Returns the fragment entry point's name.
fn check_interface(module: &Module) -> Result<String, ShaderError> {
   let mut fragments = module
      .entry_points
      .iter()
      .filter(|ep| ep.stage == ShaderStage::Fragment);
   let Some(entry) = fragments.next() else {
      return Err(ShaderError::plain(
         "no @fragment function: the background shader needs one returning @location(0) vec4f",
      ));
   };
   if fragments.next().is_some() {
      return Err(ShaderError::plain(
         "more than one @fragment function: keep one",
      ));
   }
   let builtin_only = |binding: Option<&Binding>, ty| {
      match binding {
         Some(Binding::BuiltIn(_)) => true,
         Some(Binding::Location { .. }) => false,
         None => {
            matches!(&module.types[ty].inner, TypeInner::Struct { members, .. }
               if members.iter().all(|m| matches!(m.binding, Some(Binding::BuiltIn(_)))))
         },
      }
   };
   if !entry
      .function
      .arguments
      .iter()
      .all(|arg| builtin_only(arg.binding.as_ref(), arg.ty))
   {
      return Err(ShaderError::plain(format!(
         "{} can only take builtins such as @builtin(position): there is no vertex data",
         entry.name
      )));
   }
   let returns_color = entry.function.result.as_ref().is_some_and(|result| {
      matches!(result.binding, Some(Binding::Location { location: 0, .. }))
         && module.types[result.ty].inner
            == TypeInner::Vector {
               size:   VectorSize::Quad,
               scalar: Scalar::F32,
            }
   });
   if !returns_color {
      return Err(ShaderError::plain(format!(
         "{} must return @location(0) vec4f",
         entry.name
      )));
   }
   let ours = ResourceBinding {
      group:   0,
      binding: 0,
   };
   if let Some(other) = module.global_variables.iter().find(|(_, var)| {
      var.binding
         .is_some_and(|binding| binding != ours || var.name.as_deref() != Some("sunbird"))
   }) {
      return Err(ShaderError::plain(format!(
         "{} is bound to a resource, but background shaders only get `sunbird`",
         other.1.name.as_deref().unwrap_or("a global")
      )));
   }
   Ok(entry.name.clone())
}

/// Maps a location in the theme's code plus [`PRELUDE`] back to the theme
/// file.
struct Placer {
   first_line: u32,
   code_lines: u32,
}

impl Placer {
   fn new(source: &ShaderSource) -> Self {
      let code_lines = source.code.matches('\n').count() + 1;
      Self {
         first_line: source.line.max(1),
         code_lines: u32::try_from(code_lines).unwrap_or(u32::MAX),
      }
   }

   fn error(&self, at: Option<naga::SourceLocation>, message: String) -> ShaderError {
      match at {
         Some(at) if at.line_number <= self.code_lines => {
            ShaderError {
               line: Some(self.first_line.saturating_add(at.line_number - 1)),
               column: Some(at.line_position),
               message,
            }
         },
         Some(_) => {
            ShaderError::plain(format!(
               "{message} (in Sunbird's own `sunbird` uniforms or `{VERTEX_ENTRY}`, which the \
                theme must not redefine)"
            ))
         },
         None => ShaderError::plain(message),
      }
   }
}

/// Compiles both stages of `hlsl` with `D3DCompile`.
pub fn compile(hlsl: &Hlsl) -> Result<Bytecode, String> {
   Ok(Bytecode {
      vertex: d3d_compile(&hlsl.vertex, &hlsl.vertex_entry, "vs_5_0")?,
      pixel:  d3d_compile(&hlsl.pixel, &hlsl.pixel_entry, "ps_5_0")?,
   })
}

type D3dCompileFn = unsafe extern "system" fn(
   src: *const c_void,
   len: usize,
   name: *const u8,
   defines: *const c_void,
   include: *const c_void,
   entry: *const u8,
   target: *const u8,
   flags1: u32,
   flags2: u32,
   code: *mut *mut c_void,
   errors: *mut *mut c_void,
) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
   fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
   fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}

fn d3d_compile_fn() -> Option<D3dCompileFn> {
   static FUNC: OnceLock<usize> = OnceLock::new();
   let addr = *FUNC.get_or_init(|| {
      const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
      let name = "d3dcompiler_47.dll"
         .encode_utf16()
         .chain([0])
         .collect::<Vec<u16>>();
      // SAFETY: `name` is NUL-terminated UTF-16, and the loader only searches
      // System32.
      let module = unsafe {
         LoadLibraryExW(
            name.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
         )
      };
      if module.is_null() {
         return 0;
      }
      // SAFETY: `module` is loaded and the name is NUL-terminated.
      unsafe { GetProcAddress(module, c"D3DCompile".as_ptr().cast()) }.addr()
   });
   // SAFETY: a nonzero `addr` is `D3DCompile`, whose signature is
   // `D3dCompileFn`.
   (addr != 0).then(|| unsafe { std::mem::transmute::<usize, D3dCompileFn>(addr) })
}

/// `ID3DBlob`: `GetBufferPointer` and `GetBufferSize` after `IUnknown`.
fn take_blob(blob: *mut c_void) -> Vec<u8> {
   if blob.is_null() {
      return Vec::new();
   }
   // SAFETY: `blob` is a live `ID3DBlob` that `D3DCompile` handed over with
   // one reference, released here after its bytes are copied.
   unsafe {
      let vtbl = *blob.cast::<*const usize>();
      let pointer: unsafe extern "system" fn(*mut c_void) -> *const u8 =
         std::mem::transmute(*vtbl.add(3));
      let size: unsafe extern "system" fn(*mut c_void) -> usize = std::mem::transmute(*vtbl.add(4));
      let release: unsafe extern "system" fn(*mut c_void) -> u32 =
         std::mem::transmute(*vtbl.add(2));
      let (data, len) = (pointer(blob), size(blob));
      let bytes = if data.is_null() || len == 0 {
         Vec::new()
      } else {
         std::slice::from_raw_parts(data, len).to_vec()
      };
      release(blob);
      bytes
   }
}

fn d3d_compile(source: &str, entry: &str, target: &str) -> Result<Vec<u8>, String> {
   const OPTIMIZATION_LEVEL3: u32 = 1 << 15;
   let compile = d3d_compile_fn().ok_or("d3dcompiler_47.dll has no D3DCompile")?;
   let entry = CString::new(entry).map_err(|_| "entry point name holds a NUL")?;
   let target = CString::new(target).map_err(|_| "target holds a NUL")?;
   let mut code = std::ptr::null_mut();
   let mut errors = std::ptr::null_mut();
   // SAFETY: the source pointer and length describe `source`, the names are
   // NUL-terminated, and both out pointers are valid for writes.
   let hr = unsafe {
      compile(
         source.as_ptr().cast(),
         source.len(),
         c"sunbird-background".as_ptr().cast(),
         std::ptr::null(),
         std::ptr::null(),
         entry.as_ptr().cast(),
         target.as_ptr().cast(),
         OPTIMIZATION_LEVEL3,
         0,
         &raw mut code,
         &raw mut errors,
      )
   };
   let log = String::from_utf8_lossy(&take_blob(errors))
      .trim()
      .to_owned();
   let code = take_blob(code);
   if hr < 0 || code.is_empty() {
      let first = log
         .lines()
         .find(|line| line.contains("error"))
         .unwrap_or(&log);
      return Err(format!("D3DCompile {hr:#x}: {first}"));
   }
   Ok(code)
}

#[cfg(test)]
mod tests {
   use super::*;

   fn source(code: &str) -> ShaderSource {
      ShaderSource {
         code: code.to_owned(),
         line: 10,
      }
   }

   const GLOW: &str = "
@fragment
fn main(@builtin(position) pos: vec4f) -> @location(0) vec4f {
   let d = distance(pos.xy, sunbird.mouse) / sunbird.scale;
   let glow = exp(-d * 0.01) * (0.6 + 0.4 * sin(sunbird.time));
   return vec4f(vec3f(0.1, 0.05, 0.2) + glow, 1.0);
}
";

   #[test]
   fn compiles_a_mouse_glow_to_d3d_bytecode() {
      let hlsl = translate(&source(GLOW)).expect("valid shader");
      assert!(hlsl.pixel.contains("register(b0)"), "{}", hlsl.pixel);
      let bytecode = compile(&hlsl).expect("D3DCompile");
      // Every DXBC container starts with its magic.
      assert_eq!(&bytecode.vertex[..4], b"DXBC");
      assert_eq!(&bytecode.pixel[..4], b"DXBC");
   }

   #[test]
   fn points_errors_at_the_theme_file() {
      let code = "\n@fragment\nfn main() -> @location(0) vec4f {\n   return vec4f(nope);\n}\n";
      let err = translate(&source(code)).err().expect("unknown identifier");
      assert_eq!(err.line, Some(13), "{err}");
      assert!(err.message.contains("nope"), "{err}");
   }

   #[test]
   fn refuses_what_would_overflow_or_exhaust_the_compiler() {
      let main = |body: &str| {
         source(&format!(
            "@fragment fn main(@builtin(position) pos: vec4f) -> @location(0) vec4f {{ let x = \
             pos.x; {body} }}"
         ))
      };
      let passes = |source: &ShaderSource, what: &str| {
         translate(source).expect(what);
      };
      let refused = |source: &ShaderSource, expected: &str| {
         let err = translate(source).err().expect("refused");
         assert!(err.to_string().contains(expected), "{err}");
      };
      refused(
         &main(&format!("return vec4f(x{});", "+x".repeat(2000))),
         "operators",
      );
      refused(
         &main(&format!("return pos{};", ".xyzw".repeat(2000))),
         "operators",
      );
      refused(
         &main(&format!("let b = {}true; return pos;", "!".repeat(2000))),
         "operators",
      );
      // Calls between the operators don't start the count again.
      refused(
         &main(&format!("return vec4f(x{});", "+max(x, 0.0)".repeat(1100))),
         "operators",
      );
      let nested = |k: usize| {
         let list = |item: &str| vec![item; k].join(", ");
         format!(
            "const a = array({});\nconst b = array({});\nconst c = array({});\nconst d = \
             array({});\n",
            list("0.0"),
            list("a"),
            list("b"),
            list("c")
         )
      };
      refused(
         &source(&format!(
            "{}@fragment fn main() -> @location(0) vec4f {{ return vec4f(d[0][0][0][0]); }}",
            nested(100)
         )),
         "constants",
      );

      // Long shaders that stay shallow pass, and comments count for nothing.
      passes(
         &main(&format!("/* {} */ return pos;", "-x".repeat(3000))),
         "a long comment",
      );
      let lines = "y = y * 0.5 + 0.25;\n".repeat(1500);
      passes(
         &main(&format!("var y = x; {lines} return vec4f(y);")),
         "many statements",
      );
      let table = format!(
         "const table = array({});\n@fragment fn main(@builtin(position) pos: vec4f) -> \
          @location(0) vec4f {{ return vec4f(table[u32(pos.x) % 256u]{}); }}",
         vec!["-0.5"; 256].join(", "),
         " + table[1]".repeat(40)
      );
      passes(&source(&table), "a table");
      passes(
         &source(&format!(
            "{}@fragment fn main() -> @location(0) vec4f {{ return vec4f(b[0][0]); }}",
            nested(8)
         )),
         "small nested constants",
      );
   }

   #[test]
   fn refuses_what_the_draw_cannot_feed() {
      let cases = [
         ("fn helper() {}", "no @fragment"),
         (
            "@fragment fn main(@location(0) uv: vec2f) -> @location(0) vec4f { return vec4f(uv, \
             0.0, 1.0); }",
            "builtins",
         ),
         (
            "@fragment fn main() -> @location(0) vec2f { return vec2f(0.0); }",
            "vec4f",
         ),
         (
            "@group(0) @binding(1) var<uniform> extra: f32;\n@fragment fn main() -> @location(0) \
             vec4f { return vec4f(extra); }",
            "only get `sunbird`",
         ),
         (
            "struct Sunbird { x: f32 }\n@fragment fn main() -> @location(0) vec4f { return \
             vec4f(1.0); }",
            "must not redefine",
         ),
         (
            "@group(0) @binding(0) var<uniform> other: vec4f;\n@fragment fn main() -> \
             @location(0) vec4f { return other; }",
            "only get `sunbird`",
         ),
      ];
      for (code, expected) in cases {
         let err = translate(&source(code)).err().expect(code);
         assert!(err.to_string().contains(expected), "{code}: {err}");
      }
   }

   #[test]
   fn uniforms_match_the_prelude_layout() {
      let module = naga::front::wgsl::parse_str(PRELUDE).expect("prelude parses");
      let (members, span) = module
         .types
         .iter()
         .find_map(|(_, ty)| {
            match &ty.inner {
               TypeInner::Struct { members, span } if ty.name.as_deref() == Some("Sunbird") => {
                  Some((members, *span))
               },
               _ => None,
            }
         })
         .expect("prelude declares Sunbird");
      let offset = |name: &str| {
         members
            .iter()
            .find(|m| m.name.as_deref() == Some(name))
            .map(|m| m.offset as usize)
      };
      let discord = std::mem::offset_of!(Uniforms, discord);
      let expected = [
         ("resolution", std::mem::offset_of!(Uniforms, resolution)),
         ("mouse", std::mem::offset_of!(Uniforms, mouse)),
         ("time", std::mem::offset_of!(Uniforms, time)),
         ("mouse_down", std::mem::offset_of!(Uniforms, mouse_down)),
         ("message", discord + std::mem::offset_of!(Signals, message)),
         (
            "in_voice",
            discord + std::mem::offset_of!(Signals, in_voice),
         ),
         (
            "messages",
            discord + std::mem::offset_of!(Signals, messages),
         ),
      ];
      for (name, at) in expected {
         assert_eq!(offset(name), Some(at), "{name}");
      }
      // Two vec2f and every other member one f32.
      assert_eq!(members.len(), size_of::<Uniforms>() / size_of::<f32>() - 2);
      assert_eq!(span as usize, size_of::<Uniforms>());
      assert_eq!(size_of::<Uniforms>() % 16, 0, "constant buffers come in 16 bytes");
   }

   #[test]
   fn a_shader_can_read_discord_events() {
      let code = "
@fragment
fn main(@builtin(position) pos: vec4f) -> @location(0) vec4f {
   let ping = exp(-sunbird.mention * 2.0) + exp(-sunbird.message * 4.0) * 0.3;
   let call = sunbird.in_voice * (0.5 + 0.5 * sin(sunbird.time));
   let fresh = fract(sunbird.messages * 0.618) + step(sunbird.sent, 1.0) + sunbird.dm;
   return vec4f(ping, call, fresh + sunbird.typing + sunbird.voice_changed, 1.0);
}
";
      let hlsl = translate(&source(code)).expect("translates");
      compile(&hlsl).expect("compiles");
   }
}
