//! Discord's start-at-login entry and the `discord://` link command, which
//! the runtime points at the launcher (`claim_startup` and `claim_links` in
//! `crates/ui-desktop/src/windows.rs`). Uninstalling points them back, since
//! the launcher they name is about to go.

use std::{
   ffi::OsStr,
   io,
   os::windows::ffi::OsStrExt as _,
   path::Path,
   ptr,
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Sunbird's own value in [`RUN_KEY`].
const RUN_VALUE: &str = "Sunbird";
const LINK_KEY: &str = r"Software\Classes\discord\shell\open\command";

/// `HKEY_CURRENT_USER`, a sign-extended predefined handle.
const HKEY_CURRENT_USER: isize = 0x8000_0001_u32.cast_signed() as isize;
const KEY_QUERY_VALUE: u32 = 0x0001;
const REG_SZ: u32 = 1;
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_MORE_DATA: i32 = 234;
const ERROR_NO_MORE_ITEMS: i32 = 259;

const QUOTE: u16 = b'"' as u16;
const SPACE: u16 = b' ' as u16;
const DASH: u16 = b'-' as u16;

#[link(name = "advapi32")]
unsafe extern "system" {
   fn RegCloseKey(key: isize) -> i32;
   fn RegDeleteKeyValueW(key: isize, sub_key: *const u16, value: *const u16) -> i32;
   fn RegEnumValueW(
      key: isize,
      index: u32,
      name: *mut u16,
      name_len: *mut u32,
      reserved: *mut u32,
      kind: *mut u32,
      data: *mut u8,
      data_len: *mut u32,
   ) -> i32;
   fn RegOpenKeyExW(
      key: isize,
      sub_key: *const u16,
      options: u32,
      access: u32,
      out: *mut isize,
   ) -> i32;
   fn RegSetKeyValueW(
      key: isize,
      sub_key: *const u16,
      value: *const u16,
      kind: u32,
      data: *const u16,
      len: u32,
   ) -> i32;
}

/// Removes Sunbird's start-at-login entry and points Discord's own entry and
/// its links from `launcher` back at `client`. Without a `client` the ones
/// naming `launcher` are removed. Commands naming any other program stay.
pub fn restore(launcher: &Path, client: Option<&Path>) -> Result<(), String> {
   let own = delete(RUN_KEY, &wide(RUN_VALUE)).map_err(|err| format!("Startup entry: {err}"));
   let startup = restore_values(RUN_KEY, launcher, client)
      .map_err(|err| format!("Discord's startup entry: {err}"));
   let links =
      restore_values(LINK_KEY, launcher, client).map_err(|err| format!("Discord links: {err}"));
   let failures: Vec<_> = [own, startup, links]
      .into_iter()
      .filter_map(Result::err)
      .collect();
   if failures.is_empty() {
      Ok(())
   } else {
      Err(failures.join("\n"))
   }
}

fn restore_values(sub_key: &str, launcher: &Path, client: Option<&Path>) -> io::Result<()> {
   for Value { name, text } in string_values(sub_key)? {
      let Some(args) = launcher_args(&text, launcher) else {
         continue;
      };
      match client {
         Some(client) => set(sub_key, &name, &client_command(client, args))?,
         None => delete(sub_key, &name)?,
      }
   }
   Ok(())
}

/// What Discord is started with by a `command` that starts `launcher`, from
/// the space before the first argument. `None` for any other command.
fn launcher_args<'a>(command: &'a [u16], launcher: &Path) -> Option<&'a [u16]> {
   let launcher: Vec<u16> = launcher.as_os_str().encode_wide().collect();
   let rest = command.strip_prefix(&[QUOTE])?;
   let (path, rest) = rest.split_at_checked(launcher.len())?;
   if !same_text(path, &launcher) {
      return None;
   }
   let args = rest.strip_prefix(&[QUOTE])?;
   // The launcher takes the first `--` for itself.
   Some(match args.strip_prefix(&[SPACE, DASH, DASH]) {
      Some(own) if own.first().is_none_or(|&unit| unit == SPACE) => own,
      _ => args,
   })
}

/// Whether two paths are the same one, as `OsStr::eq_ignore_ascii_case`.
fn same_text(left: &[u16], right: &[u16]) -> bool {
   let lower = |unit: u16| u8::try_from(unit).map_or(unit, |byte| byte.to_ascii_lowercase().into());
   left
      .iter()
      .map(|&unit| lower(unit))
      .eq(right.iter().map(|&unit| lower(unit)))
}

/// `client` quoted and followed by `args`, with a terminator.
fn client_command(client: &Path, args: &[u16]) -> Vec<u16> {
   std::iter::once(QUOTE)
      .chain(client.as_os_str().encode_wide())
      .chain([QUOTE])
      .chain(args.iter().copied())
      .chain([0])
      .collect()
}

/// A string value of a registry key.
struct Value {
   /// Ends in a terminator.
   name: Vec<u16>,
   /// Without a terminator.
   text: Vec<u16>,
}

/// The string values of `HKEY_CURRENT_USER\{sub_key}`, none when it does not
/// exist.
fn string_values(sub_key: &str) -> io::Result<Vec<Value>> {
   let sub_key = wide(sub_key);
   let mut key = 0;
   // SAFETY: `sub_key` is NUL-terminated and `key` receives the opened key.
   let opened = unsafe {
      RegOpenKeyExW(
         HKEY_CURRENT_USER,
         sub_key.as_ptr(),
         0,
         KEY_QUERY_VALUE,
         &raw mut key,
      )
   };
   match opened {
      0 => {},
      ERROR_FILE_NOT_FOUND => return Ok(Vec::new()),
      err => return Err(io::Error::from_raw_os_error(err)),
   }
   let mut values = Vec::new();
   let mut result = Ok(());
   // A value's name has at most 16383 characters.
   let mut name = vec![0_u16; 16384];
   let mut data = vec![0_u16; 1024];
   let mut index = 0;
   loop {
      let mut name_len = u32::try_from(name.len()).unwrap_or(u32::MAX);
      let mut data_len = u32::try_from(size_of_val(data.as_slice())).unwrap_or(u32::MAX);
      let mut kind = 0;
      // SAFETY: `key` is open for queries, and each length is its buffer's
      // size, in characters for the name and bytes for the data.
      let read = unsafe {
         RegEnumValueW(
            key,
            index,
            name.as_mut_ptr(),
            &raw mut name_len,
            ptr::null_mut(),
            &raw mut kind,
            data.as_mut_ptr().cast(),
            &raw mut data_len,
         )
      };
      let units = (data_len as usize).div_ceil(2);
      match read {
         0 => {
            if kind == REG_SZ {
               let text = &data[..units];
               let mut name = name[..name_len as usize].to_vec();
               name.push(0);
               values.push(Value {
                  name,
                  text: text.strip_suffix(&[0]).unwrap_or(text).to_vec(),
               });
            }
            index += 1;
         },
         ERROR_MORE_DATA if units > data.len() => data.resize(units, 0),
         ERROR_NO_MORE_ITEMS => break,
         err => {
            result = Err(io::Error::from_raw_os_error(err));
            break;
         },
      }
   }
   // SAFETY: opened above and closed once.
   unsafe { RegCloseKey(key) };
   result.map(|()| values)
}

/// Sets the value `name` of `HKEY_CURRENT_USER\{sub_key}` to `text`. Both end
/// in a terminator.
fn set(sub_key: &str, name: &[u16], text: &[u16]) -> io::Result<()> {
   let sub_key = wide(sub_key);
   let len = u32::try_from(size_of_val(text)).unwrap_or(u32::MAX);
   // SAFETY: the three strings are NUL-terminated and `len` is the size of
   // `text` in bytes.
   let set = unsafe {
      RegSetKeyValueW(
         HKEY_CURRENT_USER,
         sub_key.as_ptr(),
         name.as_ptr(),
         REG_SZ,
         text.as_ptr(),
         len,
      )
   };
   if set == 0 {
      Ok(())
   } else {
      Err(io::Error::from_raw_os_error(set))
   }
}

/// Deletes the value `name`, which ends in a terminator, if it exists.
fn delete(sub_key: &str, name: &[u16]) -> io::Result<()> {
   let sub_key = wide(sub_key);
   // SAFETY: both strings are NUL-terminated and outlive the call.
   match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, sub_key.as_ptr(), name.as_ptr()) } {
      0 | ERROR_FILE_NOT_FOUND => Ok(()),
      err => Err(io::Error::from_raw_os_error(err)),
   }
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
   text.as_ref().encode_wide().chain([0]).collect()
}

#[cfg(test)]
mod tests {
   use super::*;

   const LAUNCHER: &str = r"C:\Users\me\AppData\Local\Sunbird\sunbird.exe";
   const CLIENT: &str = r"C:\Users\me\AppData\Local\DiscordPhoenix\app\Discord.exe";

   fn restored(command: &str) -> Option<String> {
      let command: Vec<u16> = command.encode_utf16().collect();
      let args = launcher_args(&command, LAUNCHER.as_ref())?;
      let command = client_command(CLIENT.as_ref(), args);
      Some(String::from_utf16(command.strip_suffix(&[0]).unwrap()).unwrap())
   }

   #[test]
   fn discord_gets_back_the_commands_that_start_the_launcher() {
      for (args, kept) in [
         (r#" -- --url -- "%1""#, r#" --url -- "%1""#),
         (" --start-minimized", " --start-minimized"),
         (" --", ""),
         (" --url", " --url"),
         ("", ""),
      ] {
         assert_eq!(
            restored(&format!("\"{LAUNCHER}\"{args}")),
            Some(format!("\"{CLIENT}\"{kept}"))
         );
      }
      assert!(restored(&format!("\"{}\"", LAUNCHER.to_uppercase())).is_some());
   }

   #[test]
   fn other_commands_stay() {
      for command in [
         String::new(),
         format!("\"{CLIENT}\" --url -- \"%1\""),
         format!("{LAUNCHER} --url"),
         format!("\"{LAUNCHER}.old\""),
         format!("\"{LAUNCHER}"),
         format!("\"C:\\other.exe\" \"{LAUNCHER}\""),
      ] {
         assert_eq!(restored(&command), None, "{command}");
      }
   }

   /// A key of this test's own, deleted when it ends.
   struct Key(String);

   impl Key {
      fn values(&self) -> Vec<(String, String)> {
         let mut values: Vec<_> = string_values(&self.0)
            .unwrap()
            .into_iter()
            .map(|Value { name, text }| {
               (
                  String::from_utf16(name.strip_suffix(&[0]).unwrap()).unwrap(),
                  String::from_utf16(&text).unwrap(),
               )
            })
            .collect();
         values.sort();
         values
      }
   }

   impl Drop for Key {
      fn drop(&mut self) {
         #[link(name = "advapi32")]
         unsafe extern "system" {
            fn RegDeleteKeyW(key: isize, sub_key: *const u16) -> i32;
         }
         // SAFETY: the string is NUL-terminated and outlives the call.
         unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, wide(&self.0).as_ptr()) };
      }
   }

   #[test]
   fn only_values_starting_the_launcher_change() {
      let key = Key(format!(r"Software\SunbirdTest{}", std::process::id()));
      assert_eq!(key.values(), []);
      let other = format!(r"C:\other.exe {}", "-".repeat(5000));
      for (name, command) in [
         ("", format!("\"{LAUNCHER}\" -- --url -- \"%1\"")),
         ("Discord", format!("\"{LAUNCHER}\" --start-minimized")),
         ("Other", other.clone()),
      ] {
         set(&key.0, &wide(name), &wide(command)).unwrap();
      }

      restore_values(&key.0, LAUNCHER.as_ref(), Some(CLIENT.as_ref())).unwrap();
      let owned = |name: &str, command: String| (name.to_owned(), command);
      assert_eq!(key.values(), [
         owned("", format!("\"{CLIENT}\" --url -- \"%1\"")),
         owned("Discord", format!("\"{CLIENT}\" --start-minimized")),
         owned("Other", other.clone()),
      ]);

      restore_values(&key.0, CLIENT.as_ref(), None).unwrap();
      assert_eq!(key.values(), [owned("Other", other)]);
   }
}
