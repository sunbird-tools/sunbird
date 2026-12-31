//! The text Sunbird Settings draws, in the languages Sunbird's UI ships.
//!
//! Callers pass the English string and get it back in the chosen language, so
//! every literal stays readable where it is drawn.

use crate::language::{
   self,
   Language,
};

mod russian;

/// `english` in the language the settings use.
#[must_use]
pub fn t(english: &'static str) -> &'static str {
   translate(language::language(), english)
}

fn translate(language: Language, english: &'static str) -> &'static str {
   match language {
      Language::English => english,
      Language::Spanish => spanish(english).unwrap_or(english),
      Language::Russian => russian::russian(english).unwrap_or(english),
   }
}

/// `english` in the language the settings use, with its `{}` placeholders
/// filled from `args` in order.
#[must_use]
pub fn args(english: &'static str, args: &[&str]) -> String {
   fill(t(english), args)
}

fn fill(template: &str, args: &[&str]) -> String {
   let mut text = String::with_capacity(template.len() + 24);
   let mut rest = template;
   for arg in args {
      let Some(at) = rest.find("{}") else {
         break;
      };
      text.push_str(&rest[..at]);
      text.push_str(arg);
      rest = &rest[at + 2..];
   }
   text.push_str(rest);
   text
}

const REPOSITORY_WARNING: &str = "Plugins from {} run inside Discord as you: they can read \
   your messages, send messages and change your account. Sunbird does not review them.{}Add it \
   only if you trust whoever runs it.";

/// The repository prompt uses two paragraphs on desktop and one on mobile.
#[must_use]
pub fn repository_warning(repository: &str, separator: &str) -> String {
   args(REPOSITORY_WARNING, &[repository, separator])
}

/// Summary for the install toast, including the previous version when known.
#[must_use]
pub fn installed(plugin: &crate::installer::Installed) -> String {
   use crate::installer::Replaced;

   let name = &plugin.name;
   match &plugin.replaced {
      Replaced::Nothing => args("Installed {}", &[name]),
      Replaced::Bundled => args("Installed {} over the bundled one", &[name]),
      Replaced::Installed {
         from: Some(from),
         to: Some(to),
      } if from != to => args("Updated {} {} → {}", &[name, from, to]),
      Replaced::Installed {
         from: Some(version),
         to: Some(_),
      } => args("Reinstalled {} {}", &[name, version]),
      Replaced::Installed { .. } => args("Updated {}", &[name]),
   }
}

/// How many plugins a repository lists.
#[must_use]
pub fn plugin_count(count: usize) -> String {
   plugins(language::language(), count)
}

fn plugins(language: Language, count: usize) -> String {
   let suffix = match language {
      Language::Russian => russian_form(count, "", "а", "ов"),
      Language::English | Language::Spanish if count == 1 => "",
      Language::English | Language::Spanish => "s",
   };
   fill(translate(language, "{} plugin{}"), &[&count.to_string(), suffix])
}

/// The header's warning for features missing on this Discord build.
#[must_use]
pub fn patches_off(count: usize) -> String {
   let language = language::language();
   let noun = match language {
      Language::Russian => russian_form(count, "патч", "патча", "патчей"),
      Language::English | Language::Spanish => {
         translate(language, if count == 1 { "patch" } else { "patches" })
      },
   };
   fill(
      translate(language, "{} {} off on this Discord build"),
      &[&count.to_string(), noun],
   )
}

const fn russian_form(
   count: usize,
   one: &'static str,
   few: &'static str,
   many: &'static str,
) -> &'static str {
   if matches!(count % 100, 11..=14) {
      return many;
   }
   match count % 10 {
      1 => one,
      2..=4 => few,
      _ => many,
   }
}

/// The Spanish table: English string, then the same text with the same `{}`
/// placeholders in the same order.
#[expect(
   clippy::too_many_lines,
   clippy::match_same_arms,
   reason = "one arm per string, and a translation may repeat the English one"
)]
fn spanish(english: &str) -> Option<&'static str> {
   Some(match english {
      // First launch
      "Welcome to Sunbird" => "Te damos la bienvenida a Sunbird",
      "Sunbird is running inside Discord. Choose how it starts; you can change this \
       any time in User Settings -> Sunbird -> General." =>
         "Sunbird se ejecuta dentro de Discord. Elige cómo se inicia. Puedes cambiarlo en \
          cualquier momento en Ajustes de usuario -> Sunbird -> General.",

      // General
      "General" => "General",
      "Chat" => "Chat",
      "Expand long drafts" => "Ampliar los borradores largos",
      "Use the full width below plugin buttons when your message wraps." =>
         "Usa todo el ancho debajo de los botones de los complementos si el mensaje ocupa varias \
          líneas.",
      "Download the newest Sunbird loader and update plugins each time the launcher starts \
       Discord." =>
         "Descarga el último cargador de Sunbird y actualiza los complementos cada vez que el \
          lanzador inicia Discord.",
      "Could not save Sunbird's settings: {}" =>
         "No se pudieron guardar los ajustes de Sunbird: {}",
      "Language" => "Idioma",
      "Follow Discord" => "Seguir a Discord",
      "The language Sunbird's settings use. Following Discord changes with Discord's language." =>
         "El idioma que usan los ajustes de Sunbird. Si sigues a Discord, cambia con el idioma de \
          Discord.",
      "Developer" => "Desarrollador",
      "Startup" => "Inicio",
      "Staff Unlock" => "Desbloqueo de staff",
      "Unlock Discord staff-only settings, experiments, and internal developer menus." =>
         "Desbloquea los ajustes, experimentos y menús internos de desarrollador exclusivos del \
          staff de Discord.",
      "Developer Mode" => "Modo desarrollador",
      "Unlock unsupported options such as installing any Windows Discord build from manifests. \
       You will not receive support while this is enabled." =>
         "Desbloquea opciones no compatibles, como instalar cualquier versión de Discord para \
          Windows desde manifiestos. No recibirás soporte mientras esté activado.",
      "Runtime Console & DevTools" => "Consola del runtime y DevTools",
      "Evaluate JavaScript in QuickJS and view live runtime logs ({})." =>
         "Ejecuta JavaScript en QuickJS y consulta los registros del runtime en vivo ({}).",
      "Open DevTools" => "Abrir DevTools",
      "Plugins are off for this start. Restart to load them again." =>
         "Los complementos están desactivados en este inicio. Reinicia para volver a cargarlos.",
      "Restart Normally" => "Reiniciar normalmente",
      "Restart Without Plugins" => "Reiniciar sin complementos",
      "Restart Discord with every plugin off for one start, to find one that crashes or freezes \
       it. Your plugin choices are kept." =>
         "Reinicia Discord con todos los complementos desactivados durante un inicio para \
          encontrar el que lo bloquea o lo cierra. Tus elecciones se conservan.",
      "Safe Mode" => "Modo seguro",
      "Start Sunbird on login" => "Iniciar Sunbird al iniciar sesión",
      "Open Discord with Sunbird when you sign in to your computer." =>
         "Abre Discord con Sunbird cuando inicies sesión en tu equipo.",
      "Start minimized on login" => "Iniciar minimizado al iniciar sesión",
      "Open Discord in the system tray when Sunbird starts at Windows sign-in." =>
         "Abre Discord en la bandeja del sistema cuando Sunbird se inicie con Windows.",
      "Auto-update Sunbird on launch" => "Actualizar Sunbird automáticamente al iniciar",
      "Download the newest Sunbird loader each time the launcher starts Discord." =>
         "Descarga el loader más reciente de Sunbird cada vez que el lanzador abre Discord.",
      "Patch Health" => "Estado de los parches",
      "Some features did not hook on this Discord build and are off: {}. The rest of Sunbird \
       works." =>
         "Algunas funciones no se engancharon en esta versión de Discord y están desactivadas: \
          {}. El resto de Sunbird funciona.",
      "Sunbird Updates" => "Actualizaciones de Sunbird",
      "Checking which Discord build Prerelease needs..." =>
         "Comprobando qué versión de Discord necesita Prerelease...",
      "Get Sunbird builds from the prerelease branch before they reach a release. They can break: \
       if one won't start, run Sunbird's installer or launcher with --channel stable." =>
         "Obtén compilaciones de Sunbird desde la rama prerelease antes de que lleguen a una \
          versión estable. Pueden fallar: si una no arranca, ejecuta el instalador o el lanzador \
          de Sunbird con --channel stable.",
      "On the prerelease channel (build {}). Turn this off to go back to Stable." =>
         "Estás en el canal prerelease (compilación {}). Desactívalo para volver a Stable.",
      "On {} until Discord restarts, then {}." =>
         "En {} hasta que Discord se reinicie; después, {}.",
      "Prerelease Channel" => "Canal prerelease",
      "Restart Needed" => "Reinicio necesario",
      "The launcher fetches Sunbird from {} when it starts Discord again." =>
         "El lanzador obtendrá Sunbird de {} cuando vuelva a iniciar Discord.",
      "Restart Discord" => "Reiniciar Discord",
      "Download" => "Descargar",
      "Cancel" => "Cancelar",
      "Downloading Discord {} for Prerelease" => "Descargando Discord {} para Prerelease",
      "Channel not switched" => "Canal no cambiado",
      "Couldn't check which Discord build {} needs ({}). Sunbird stays on Stable; try again \
       when you're online." =>
         "No se pudo comprobar qué versión de Discord necesita {} ({}). Sunbird se queda en \
          Stable; inténtalo de nuevo cuando tengas conexión.",
      "{}'s discord.json has no valid Discord version." =>
         "El discord.json de {} no tiene una versión de Discord válida.",
      "Sunbird can't read which Discord build is installed, so it can't check it against \
       Discord {}, which {} needs." =>
         "Sunbird no puede leer qué versión de Discord está instalada, así que no puede \
          compararla con Discord {}, que necesita {}.",
      "Prerelease needs Discord {}, and Sunbird can only update a Discord that install-discord.sh \
       installed. Update this one to {} first, or install it with `{}`." =>
         "Prerelease necesita Discord {}, y Sunbird solo puede actualizar un Discord instalado \
          por install-discord.sh. Actualiza este a {} primero, o instálalo con `{}`.",
      "Prerelease needs Discord {}. Update Discord to {} or newer first (Discord's own updater \
       does), then turn this on again." =>
         "Prerelease necesita Discord {}. Actualiza Discord a {} o una versión más reciente \
          primero (lo hace el propio actualizador de Discord) y luego vuelve a activar esto.",
      "A Discord download is running. Turn this on again once it's done." =>
         "Hay una descarga de Discord en curso. Vuelve a activar esto cuando termine.",
      "A Discord download is running. Try again once it's done." =>
         "Hay una descarga de Discord en curso. Inténtalo de nuevo cuando termine.",
      "Discord {} is downloaded. Restart Discord to install it." =>
         "Discord {} se ha descargado. Reinicia Discord para instalarlo.",
      "Discord {} is downloaded. Restart Discord to install it with Sunbird {}." =>
         "Discord {} se ha descargado. Reinicia Discord para instalarlo con Sunbird {}.",
      "Couldn't save the channel: {}" => "No se pudo guardar el canal: {}",
      "{} The download was removed." => "{} Se eliminó la descarga.",
      "Discord {} didn't download: {}. Sunbird stays on Stable." =>
         "Discord {} no se descargó: {}. Sunbird se queda en Stable.",
      "Stable is tested with Discord {}, older than the installed {}, so some features may be \
       off until Stable catches up. Sunbird never downgrades Discord." =>
         "Stable se ha probado con Discord {}, anterior a la versión instalada {}, así que \
          algunas funciones pueden estar desactivadas hasta que Stable se actualice. Sunbird \
          nunca degrada Discord.",
      "Enable Sunbird Developer Mode?" => "¿Activar el modo desarrollador de Sunbird?",
      "No support while enabled" => "Sin soporte mientras esté activado",
      "Developer Mode unlocks unsupported tools such as installing unverified or older Discord \
       builds from manifests. Builds installed this way can break Sunbird patches or crash \
       Discord.\n\nYou will not receive support while Developer Mode is enabled." =>
         "El modo desarrollador desbloquea herramientas no compatibles, como instalar versiones \
          de Discord antiguas o sin verificar desde manifiestos. Las versiones instaladas así \
          pueden romper los parches de Sunbird o hacer que Discord falle.\n\nNo recibirás soporte \
          mientras el modo desarrollador esté activado.",
      "Enable Developer Mode" => "Activar modo desarrollador",
      "Discord Manifest Builds" => "Versiones de Discord desde manifiestos",
      "Fetching live Discord manifests (canary, development, ptb, stable) and Sunbird's pinned \
       build..." =>
         "Obteniendo los manifiestos de Discord (canary, development, ptb, stable) y la versión \
          fijada de Sunbird...",
      "Loading..." => "Cargando...",
      "Developer Mode: select any Discord build from live manifests (including downgrades and \
       channel switches) or enter a custom channel and version." =>
         "Modo desarrollador: elige cualquier versión de Discord de los manifiestos (incluidas \
          versiones anteriores y cambios de canal) o introduce un canal y una versión \
          personalizados.",
      "Working..." => "Trabajando...",
      "Install" => "Instalar",
      "Custom..." => "Personalizado...",
      "Refresh" => "Actualizar",
      "Select build" => "Elegir versión",
      "A Discord download is already in progress." => "Ya hay una descarga de Discord en curso.",
      "A Discord download is already running." =>
         "Ya hay una descarga de Discord en marcha.",
      "Discord {} is installed." => "Discord {} está instalado.",
      "{} and {}" => "{} y {}",
      "Discord {} is installed, a build Sunbird {} is tested with." =>
         "Discord {} está instalado, una versión con la que se ha probado Sunbird {}.",
      " Sunbird runs its {} loader on it." => " Sunbird usa ahí su cargador {}.",
      "Discord {} is installed. Sunbird {} is tested with {}, so some features may be off.{}" =>
         "Discord {} está instalado. Sunbird {} se ha probado con {}, así que algunas funciones \
          pueden estar desactivadas.{}",
      "Sunbird {} is tested with Discord {}." =>
         "Sunbird {} se ha probado con Discord {}.",
      "Checking for the Discord build Sunbird supports..." =>
         "Buscando la versión de Discord compatible con Sunbird...",
      "Discord {} is up to date." => "Discord {} está actualizado.",
      "{} Sunbird updates Discord when it was installed with `curl -fsSL \
       https://assets.sunbird.tools/plugins/install-discord.sh | sh`. An AppImage can't be \
       updated in place." =>
         "{} Sunbird actualiza Discord cuando se instaló con `curl -fsSL \
          https://assets.sunbird.tools/plugins/install-discord.sh | sh`. Una AppImage no se \
          puede actualizar en el sitio.",
      "{} Discord's own updater picks this install's builds, so Sunbird can't keep it \
       on one it has tested." =>
         "{} El actualizador de Discord elige las versiones de esta instalación, así que Sunbird \
          no puede mantenerla en una que haya probado.",
      "{} Discord {} is a {} MB download." => "{} Discord {} ocupa {} MB de descarga.",
      "Downloading {}: {} of {} MB ({} MB/s)" =>
         "Descargando {}: {} de {} MB ({} MB/s)",
      "Checked. Unpacking {}..." => "Comprobado. Desempaquetando {}...",
      "{} is downloaded. Restart Discord to install it." =>
         "{} se ha descargado. Reinicia Discord para instalarlo.",
      "Discord update failed: {}" => "Error al actualizar Discord: {}",
      "Waiting for the Discord download..." =>
         "Esperando a que termine la descarga de Discord...",
      "Downloading Discord {} ({} MB)..." => "Descargando Discord {} ({} MB)...",
      "Enter '<channel> <version>', e.g. 'canary 2.0.100809'." =>
         "Escribe '<channel> <version>', por ejemplo 'canary 2.0.100809'.",
      "Unknown channel '{}'. Use canary, development, ptb, or stable." =>
         "Canal desconocido '{}'. Usa canary, development, ptb o stable.",
      "Invalid version '{}'. Use a dotted version like 2.0.100809 or 2.0.1." =>
         "Versión no válida '{}'. Usa una versión con puntos, como 2.0.100809 o 2.0.1.",
      "No manifest build is selected." =>
         "No hay ninguna versión de manifiesto seleccionada.",
      "Couldn't restart Discord: {}" => "No se pudo reiniciar Discord: {}",
      "Could not save Sunbird's startup settings: {}" =>
         "No se pudieron guardar los ajustes de inicio de Sunbird: {}",
      "Channel & version (e.g. canary 2.0.100809 or development 2.0.1)" =>
         "Canal y versión (p. ej. canary 2.0.100809 o development 2.0.1)",
      "Checking..." => "Comprobando...",
      "Check Again" => "Comprobar de nuevo",
      "Try Again" | "Retry" => "Reintentar",
      "Sunbird Discord Server" => "Servidor de Discord de Sunbird",
      "Get help, report bugs, and follow new releases." =>
         "Obtén ayuda, informa de errores y sigue las nuevas versiones.",
      "Join Server" => "Unirse al servidor",
      "Checking for updates..." => "Buscando actualizaciones...",
      "Sunbird {} is ready. Restart to apply it." =>
         "Sunbird {} está listo. Reinicia para aplicarlo.",
      "Restart Sunbird" => "Reiniciar Sunbird",
      "Sunbird {} was installed, but the restart did not load it: {}." =>
         "Sunbird {} se instaló, pero el reinicio no lo cargó: {}.",
      "Apply Updates" => "Aplicar actualizaciones",
      "Plugin updates ready: {}" => "Actualizaciones de complementos listas: {}",
      "Plugin updates ready: {} · {}" =>
         "Actualizaciones de complementos listas: {} · {}",
      " (restart to apply)" => " (reinicia para aplicar)",
      " (restart to update)" => " (reinicia para actualizar)",
      "Plugin updates ready: {} · Sunbird {} available{}" =>
         "Actualizaciones de complementos listas: {} · Sunbird {} disponible{}",
      "Sunbird {} is available." => "Sunbird {} está disponible.",
      "Sunbird {} is available — restart Sunbird to update." =>
         "Sunbird {} está disponible. Reinicia Sunbird para actualizarlo.",
      "Check for Updates" => "Buscar actualizaciones",
      "Development build: loader updates are off" =>
         "Compilación de desarrollo: las actualizaciones del cargador están desactivadas",
      "Development build ({}): loader updates are off" =>
         "Compilación de desarrollo ({}): las actualizaciones del cargador están desactivadas",
      "Sunbird {} is up to date." => "Sunbird {} está actualizado.",
      "Sunbird is up to date" => "Sunbird está actualizado",
      "{}. Plugins are up to date." => "{}. Los complementos están actualizados.",
      "Plugins are up to date" => "Los complementos están actualizados",
      "Sunbird {} is up to date (build {})." =>
         "Sunbird {} está actualizado (compilación {}).",
      "{}. Sunbird {} (build {})." => "{}. Sunbird {} (compilación {}).",

      // Page shell
      "v{} · No plugins installed yet" => "v{} · Aún no hay complementos instalados",
      "v{} · {} of {} plugins on" => "v{} · {} de {} complementos activados",
      "Reload All" => "Recargar todo",
      "patch" => "parche",
      "patches" => "parches",
      "{} {} off on this Discord build" =>
         "{} {} sin funcionar en esta versión de Discord",
      "Safe mode: plugins off" => "Modo seguro: complementos desactivados",
      "Restart to apply" => "Reinicia para aplicar",
      "Update available" => "Actualización disponible",
      "Plugins" => "Complementos",
      "Themes" => "Temas",
      "Plugin Catalog" => "Catálogo de complementos",
      "Updater" => "Actualizador",
      "Show All" => "Mostrar todos",
      "Show Enabled" => "Mostrar activados",
      "Show Disabled" => "Mostrar desactivados",
      "Desktop Ready" => "Listos para escritorio",
      "Partial Desktop Support" | "Partial desktop support" =>
         "Soporte parcial en escritorio",
      "Unsupported" => "No compatible",
      "Partial Desktop" => "Parcial en escritorio",

      // Plugins
      "Search plugins" => "Buscar complementos",
      "{}. Find it in Plugins." => "{}. Lo encontrarás en Complementos.",
      "Open Plugin Catalog to install plugins." =>
         "Abre el catálogo de complementos para instalar algunos.",
      "No plugins match the current filters." =>
         "Ningún complemento coincide con los filtros actuales.",
      "Install from URL" => "Instalar desde una URL",
      "Install from File" => "Instalar desde un archivo",
      "Open Plugins Folder" => "Abrir carpeta de complementos",
      "Open Themes Folder" => "Abrir carpeta de temas",
      "Import Plugin List" => "Importar lista de complementos",
      "Export Plugin List" => "Exportar lista de complementos",
      "Copied your plugin list, paste it into {} to share it" =>
         "Se copió la lista de complementos. Pégala en {} para compartirla.",
      "Copied your plugin list, save it as {} to share it" =>
         "Se copió la lista de complementos. Guárdala como {} para compartirla.",
      "Export failed: {}" => "Error al exportar: {}",
      "Import failed: {}" => "Error al importar: {}",
      "Import plugin list?" => "¿Importar la lista de complementos?",
      "Sets the switches and settings of the {} plugins the list names to match it." =>
         "Se aplicarán los ajustes y el estado de activación de los complementos de la lista. \
          Total: {}.",
      "Installs {} from Sunbird's catalog." =>
         "Se instalarán estos complementos del catálogo de Sunbird: {}.",
      "Import" => "Importar",
      ", installed {}" => ", instalados: {}",
      ". Not in the catalog: {}" => ". No están en el catálogo: {}",
      ". Could not install {}" => ". No se pudieron instalar: {}",
      ". Skipped {} settings" => ". Ajustes omitidos: {}",
      "Enable All" => "Activar todos",
      "Disable All" => "Desactivar todos",
      "Broken on this Discord build" => "Roto en esta versión de Discord",
      "Nothing here" => "No hay nada aquí",

      // Catalog
      "Repositories" => "Repositorios",
      "Add Repository" | "Add repository" => "Añadir repositorio",
      "Remove Repository" | "Remove repository" => "Eliminar repositorio",
      "Add this repository?" => "¿Añadir este repositorio?",
      "Unreviewed plugins" => "Complementos sin revisar",
      "Plugins from {} run inside Discord as you: they can read your messages, send messages and \
       change your account. Sunbird does not review them.{}Add it only if you trust whoever runs \
       it." =>
         "Los complementos de {} actúan en Discord en tu nombre. Pueden leer y enviar mensajes y \
          modificar tu cuenta. Sunbird no los revisa.{}Añade el repositorio solo si confías en \
          quien lo administra.",
      "Fetching catalog..." => "Obteniendo el catálogo...",
      "Loading official plugins from assets.sunbird.tools." =>
         "Cargando los complementos oficiales de assets.sunbird.tools.",
      "Could not reach catalog" => "No se pudo conectar con el catálogo",
      "Plugin Repositories" => "Repositorios de complementos",
      "Sunbird does not review plugins from these. Install only from people you trust." =>
         "Sunbird no revisa los complementos de estos repositorios. Instala solo los de personas \
          de confianza.",
      "{} plugin{}" => "{} complemento{}",
      "Could not load: {}" => "No se pudo cargar: {}",
      "Remove" | "Delete" => "Eliminar",
      " · Note: " => " · Nota: ",
      "Unofficial repository: {}" => "Repositorio no oficial: {}",
      "Reinstall" => "Reinstalar",
      "Hide Installed" => "Ocultar instalados",
      "Show Installed" => "Mostrar instalados",

      // A plugin's page
      "About" => "Acerca de",
      "Settings" => "Ajustes",
      "Turn the plugin on to change them." => "Activa el complemento para cambiarlos.",
      "v{} by {}" => "v{} de {}",
      "By {}" => "Por {}",
      "No permissions" => "Sin permisos",
      "Reaches {}" => "Accede a {}",
      "Unsupported on this platform" => "No compatible con esta plataforma",
      "Not working on this Discord build: {}" =>
         "No funciona en esta versión de Discord: {}",
      "Error: {}" => "Error: {}",
      "Edit Code" => "Editar código",
      "Reload" => "Recargar",
      "This uninstalls the plugin. If it replaced a bundled plugin, the bundled version will be \
       restored." =>
         "Se desinstalará el complemento. Si reemplazó a uno integrado, se restaurará la \
          versión integrada.",
      "Failed to remove {}: {}" => "No se pudo eliminar {}: {}",
      "Run" => "Ejecutar",
      "Not set" => "Sin definir",
      "Set" => "Definido",
      "Clear" => "Borrar",
      "Input unavailable" => "Entrada no disponible",
      "Enter a new value" => "Introduce un valor nuevo",
      "Recording..." => "Grabando...",
      "Edit Keybind" => "Editar atajo",
      "Stop Recording" => "Detener grabación",
      "Edit" => "Editar",
      "None" => "Ninguno",
      "{} and {} more" => "{} y {} más",
      "Edit Plugin · {}" => "Editar complemento · {}",
      "Copy Source" => "Copiar código",
      "Preview" => "Vista previa",
      "Save & Reload" => "Guardar y recargar",
      "Copied plugin source" => "Código del complemento copiado",
      "Copy failed: {}" => "No se pudo copiar: {}",
      "Could not read text field" | "Could not read the text field" =>
         "No se pudo leer el campo de texto",
      "Not saved: {}" => "No guardado: {}",
      "Not saved, it failed to start: {}" => "No guardado, no se pudo iniciar: {}",
      "Save failed: {}" => "No se pudo guardar: {}",
      "Saved & reloaded {}" => "Se guardó y recargó {}",
      "Search for a plugin..." => "Buscar un complemento...",
      "// Plugin JavaScript source..." => "// Código JavaScript del complemento...",
      "Native TextArea could not be resolved on this Discord build." =>
         "No se pudo resolver el TextArea nativo en esta versión de Discord.",
      "Native TextInput could not be resolved on this Discord build." =>
         "No se pudo resolver el TextInput nativo en esta versión de Discord.",
      "Close" => "Cerrar",
      "Install Plugin" => "Instalar complemento",
      "Install Plugin from URL" => "Instalar complemento desde URL",
      "Paste an https:// URL pointing to a Sunbird .js or .wasm plugin." =>
         "Pega una URL https:// que apunte a un complemento .js o .wasm de Sunbird.",
      "Could not read URL field" => "No se pudo leer el campo de URL",
      "Enter an https:// link to a plugin .js file" =>
         "Introduce un enlace https:// a un archivo .js de complemento",
      "Downloading and installing plugin..." =>
         "Descargando e instalando el complemento...",
      "Save" => "Guardar",
      "Send" => "Enviar",
      "Add" => "Añadir",

      // Themes
      "Custom Color" => "Color personalizado",
      "Background color" => "Color de fondo",
      "Use the gear to pick a color for light and dark mode." =>
         "Usa el engranaje para elegir un color para los modos claro y oscuro.",
      "Import Theme (.css, .json, .zip) or Icon Pack (.json)" =>
         "Importar tema (.css, .json, .zip) o paquete de iconos (.json)",
      "Themes and Icon Packs" => "Temas y paquetes de iconos",
      "Theme or icon pack link (https://...)" => "Enlace al tema o paquete de iconos (https://...)",
      "Install from File or ZIP" => "Instalar desde un archivo o ZIP",
      "Import an icon pack from a link or a file, or put one in the icon-packs folder." =>
         "Importa un paquete de iconos desde un enlace o archivo, o colócalo en la carpeta \
          icon-packs.",
      "Auto-update themes" => "Actualizar temas automáticamente",
      "Check HTTPS links when Discord starts. Locally edited themes stay unchanged." =>
         "Comprueba los enlaces HTTPS al iniciar Discord. Los temas editados localmente no se \
          modifican.",
      "{} is larger than {} bytes" => "{} supera los {} bytes",
      "Icon pack {} on" => "Paquete de iconos {} activado",
      "Icon pack {} off" => "Paquete de iconos {} desactivado",
      "Icon pack {} is off" => "El paquete de iconos {} está desactivado",
      "{} icons" => "Iconos: {}",
      "Author: {}" => "Autor: {}",
      "Version: {}" => "Versión: {}",
      "Folder: icon-packs/{}" => "Carpeta: icon-packs/{}",
      "{} icon pack" => "Paquete de iconos {}",
      "Delete icon pack {}?" => "¿Eliminar el paquete de iconos {}?",
      "The pack is removed from the icon-packs folder. Import it again to get it back." =>
         "El paquete se eliminará de la carpeta icon-packs. Vuelve a importarlo para recuperarlo.",
      "Icon pack" => "Paquete de iconos",
      "Icon packs" => "Paquetes de iconos",
      "Icons" => "Iconos",
      "Folder" => "Carpeta",
      "Description" => "Descripción",
      "Corner radius: {}%" => "Radio de las esquinas: {}%",
      "Import a .theme.css file or link, or put one in the themes folder." =>
         "Importa un archivo o enlace .theme.css, o coloca uno en la carpeta de temas.",
      "One theme shows at a time. Turning it off brings back Discord's colors." =>
         "Solo se muestra un tema a la vez. Al desactivarlo vuelven los colores de Discord.",
      "This Discord build can't be themed, so themes can be managed but not shown." =>
         "Esta versión de Discord no admite temas, así que puedes gestionarlos pero no \
          mostrarlos.",
      "Theme {} on" => "Tema {} activado",
      "Theme {} off" => "Tema {} desactivado",
      "Theme {} is off" => "El tema {} está desactivado",
      "Deleted {}, but its settings stay in themes.json for now: {}" =>
         "Se eliminó {}, pero sus ajustes permanecen en themes.json por ahora: {}",
      "Deleted {}" => "Se eliminó {}",
      "Delete {}?" | "Remove {}?" => "¿Eliminar {}?",
      "The file is removed from the themes folder. Import it again to get it back." =>
         "El archivo se elimina de la carpeta de temas. Impórtalo de nuevo para recuperarlo.",
      "Not imported: {}" => "No se importó: {}",
      "Updated" => "Actualizado",
      "Imported" => "Importado",
      "{} {}" => "{} {}",
      "Reading {}: {}" => "Leyendo {}: {}",
      "Theme link (https://.../name.theme.css)" =>
         "Enlace del tema (https://.../name.theme.css)",
      "Theme links must start with https://" =>
         "Los enlaces de temas deben empezar por https://",
      "Downloading the theme: {}" => "Descargando el tema: {}",
      "Downloading the theme: HTTP {}" => "Descargando el tema: HTTP {}",
      "Theme settings need Discord's dialogs, which this build doesn't have" =>
         "Los ajustes de temas necesitan los diálogos de Discord, que esta versión no tiene",
      "{} has no settings" => "{} no tiene ajustes",
      "{} was deleted" => "{} se eliminó",
      "Saving {}'s settings: {}" => "Guardando los ajustes de {}: {}",
      "Changes show right away and stay with this theme." =>
         "Los cambios se aplican al instante y se guardan con este tema.",
      "Reset" => "Restablecer",
      "Done" => "Listo",
      "{} (this Discord build can't edit it here)" =>
         "{} (esta versión de Discord no permite editarlo aquí)",
      "by {}" => "por {}",

      // Toasts and dialogs opened from the settings
      "Could not remove repository: {}" => "No se pudo eliminar el repositorio: {}",
      "Could not read source for {}" => "No se pudo leer el código de {}",
      "Install failed: {}" => "La instalación falló: {}",
      "Plugin repository: an https:// index URL or a GitHub owner/repo" =>
         "Repositorio de complementos: una URL de índice https:// o un owner/repo de GitHub",
      "Added repository {}" => "Repositorio {} añadido",
      "Could not add repository: {}" => "No se pudo añadir el repositorio: {}",
      "{} is no longer in that repository" => "{} ya no está en ese repositorio",
      "Prerelease needs Discord {} ({} MB)" => "Prerelease necesita Discord {} ({} MB)",
      "Discord {} is installed. Sunbird stays on Stable until Discord {} is downloaded and \
       checked, and the next restart installs both." =>
         "Discord {} está instalado. Sunbird permanece en Stable hasta que se descargue y \
          compruebe Discord {}, y el próximo reinicio instala ambos.",
      "Discord update failed" => "Error al actualizar Discord",
      "Discord update for Sunbird {}" => "Actualización de Discord para Sunbird {}",
      "Discord {} is ready to download ({} MB). Sunbird is tested with this build, and the next \
       restart installs it." =>
         "Discord {} está listo para descargarse ({} MB). Sunbird se ha probado con esta versión, \
          y el próximo reinicio la instala.",
      "Downloading Discord {}" => "Descargando Discord {}",
      "Its progress shows in {}." => "Su progreso se muestra en {}.",
      "{} Download it from {}." => "{} Descárgalo desde {}.",
      "{} is ready" => "{} está listo",
      "Restart Discord to install it with the Sunbird update. Later installs both the next time \
       Discord starts." =>
         "Reinicia Discord para instalarlo con la actualización de Sunbird. Si eliges Más tarde, \
          ambos se instalan la próxima vez que Discord se inicie.",
      "Restart Discord to install it. Later installs it the next time Discord starts." =>
         "Reinicia Discord para instalarlo. Si eliges Más tarde, se instalará la próxima vez que \
          Discord se inicie.",
      "Restart Discord from {} to install it." =>
         "Reinicia Discord desde {} para instalarlo.",
      "User Settings -> Sunbird -> Updater" =>
         "Ajustes de usuario -> Sunbird -> Actualizador",
      "Later" => "Más tarde",
      "Restart" => "Reiniciar",
      "Switch to Stable" => "Volver a Stable",
      "Sunbird Prerelease needs Discord {}" => "Sunbird Prerelease necesita Discord {}",
      "It's downloaded. Restart Discord to install it, or switch back to Stable." =>
         "Ya está descargado. Reinicia Discord para instalarlo, o vuelve a Stable.",
      "Discord {} is installed. {} Or switch back to Stable." =>
         "Discord {} está instalado. {} O vuelve a Stable.",
      "Sunbird Prerelease needs Discord {} ({} MB)" =>
         "Sunbird Prerelease necesita Discord {} ({} MB)",
      "Discord {} is installed, and this prerelease is tested with {}. Download it, or switch \
       back to Stable." =>
         "Discord {} está instalado, y esta versión prerelease se ha probado con {}. Descárgala o \
          vuelve a Stable.",
      " 1 patch is off on this Discord build." =>
         " 1 parche está desactivado en esta versión de Discord.",
      " {} patches are off on this Discord build." =>
         " {} parches están desactivados en esta versión de Discord.",
      "Discord {} isn't tested with this prerelease" =>
         "Discord {} no se ha probado con esta versión prerelease",
      "Some features may be off. Sunbird Prerelease is tested with Discord {}.{}" =>
         "Algunas funciones pueden estar desactivadas. Sunbird Prerelease se ha probado con \
          Discord {}.{}",
      "{} Open User Settings -> Sunbird -> Updater." =>
         "{} Abre Ajustes de usuario -> Sunbird -> Actualizador.",
      "Sunbird switches to {} when Discord restarts" =>
         "Sunbird cambia a {} cuando Discord se reinicie",
      "The launcher brings the {} loader." => "El lanzador trae el cargador de {}.",
      "Couldn't restart without plugins: {}" =>
         "No se pudo reiniciar sin complementos: {}",

      // Mobile settings
      "Expand message box" => "Ampliar el cuadro de mensaje",
      "Move the message box above plugin buttons when text no longer fits beside them" =>
         "Mueve el cuadro de mensaje encima de los botones de los complementos cuando el texto \
          ya no quepa a su lado",
      "App icon" => "Icono de la aplicación",
      "Icon" => "Icono",
      "Discord's" => "El de Discord",
      "Custom image" => "Imagen personalizada",
      "Choose image" => "Elegir imagen",
      "Use Discord's icon" => "Usar el icono de Discord",
      "The installed APK could not be read." => "No se pudo leer el APK instalado.",
      "This Discord is signed with another key, so pick the icon in the app that patched it." =>
         "Esta versión de Discord está firmada con otra clave. Elige el icono en la app que la \
          parcheó.",
      "Discord is installed from split APKs. Patch it into one APK on the site to change its \
       icon here." =>
         "Discord se instaló a partir de varios APK. Para cambiar el icono aquí, usa el sitio \
          para crear un solo APK con el parche.",
      "Installed Discord" => "Versión instalada de Discord",
      "Changing the icon, Android's installer opens when it is ready." =>
         "Cambiando el icono. El instalador de Android se abrirá cuando esté listo.",
      "Android's installer has it. Tap Update there, then open Discord again." =>
         "Pulsa Actualizar en el instalador de Android y vuelve a abrir Discord.",
      "To go back to Discord's icon, patch Discord again without one." =>
         "Para recuperar el icono de Discord, vuelve a aplicar el parche sin elegir un icono.",
      "registry pointer swap" => "sustitución del puntero en el registro",
      "Back" => "Atrás",
      "Console" => "Consola",
      "Debug" => "Depuración",
      "Discord" => "Discord",
      "Discord update" => "Actualización de Discord",
      "Enabled" => "Activado",
      "File" => "Archivo",
      "Info" => "Información",
      "Name" => "Nombre",
      "Author" => "Autor",
      "Permissions" => "Permisos",
      "Gateway events" => "Eventos del gateway",
      "Event rewrites" => "Reescrituras de eventos",
      "Gateway sends" => "Envíos del gateway",
      "Discord API reads" => "Lecturas de la API de Discord",
      "Discord API writes" => "Escrituras de la API de Discord",
      "Web requests" => "Solicitudes web",
      "Open links" => "Abrir enlaces",
      "Plugin database" => "Base de datos del complemento",
      "Save files" => "Guardar archivos",
      "Pick files" => "Elegir archivos",
      "Messages" => "Mensajes",
      "Global shortcuts" => "Atajos de teclado globales",
      "Inter-plugin communication" => "Comunicación entre complementos",
      "Hooks" => "Hooks",
      "Native code" => "Código nativo",
      "every event and the message cache" => "todos los eventos y la caché de mensajes",
      "change or drop events" => "cambiar o descartar eventos",
      "change or drop what Discord sends, like presence and voice" =>
         "cambiar o descartar lo que Discord envía, como la presencia y la voz",
      "read anything as you" => "leer cualquier cosa como tú",
      "change anything as you" => "cambiar cualquier cosa como tú",
      "any host" => "cualquier host",
      "any website or app" => "cualquier sitio web o aplicación",
      "read and write its own SQLite database" =>
         "leer y escribir en su propia base de datos SQLite",
      "save new files on your device" => "guardar archivos nuevos en tu dispositivo",
      "read files you choose on a phone" => "leer los archivos que elijas en el teléfono",
      "read and rewrite" => "leer y reescribir",
      "keys pressed in any app" => "teclas pulsadas en cualquier aplicación",
      "exchange data with other plugins" => "intercambiar datos con otros complementos",
      "full access" => "acceso total",
      "runs its own code, unchecked" => "ejecuta su propio código sin control",
      "Plugin" => "Complemento",
      "Runtime" => "Runtime",
      "Site" => "Sitio",
      "Status" => "Estado",
      "Theme" => "Tema",
      "Version" => "Versión",
      "View" => "Ver",
      "Update" => "Actualizar",
      "Updates" => "Actualizaciones",
      "Updating" => "Actualizando",
      "Updating..." => "Actualizando...",
      "Installed" => "Instalado",
      "Installing..." => "Instalando...",
      "Uninstall" => "Desinstalar",
      "Install plugin" => "Instalar complemento",
      "Edit code" => "Editar código",
      "Save and restart" => "Guardar y reiniciar",
      "Try again" => "Reintentar",
      "Check for updates" => "Buscar actualizaciones",
      "Ready to install" => "Listo para instalar",
      "Open the installer" => "Abrir el instalador",
      "Login kept" => "Sesión conservada",
      "Discord is up to date" => "Discord está actualizado",
      "Update failed" => "Error de actualización",
      "The update failed" => "La actualización falló",
      "Updating Discord" => "Actualizando Discord",
      "Discord update available" => "Actualización de Discord disponible",
      "Discord {}" => "Discord {}",
      "Get ready" => "Preparando",
      "Native libraries" => "Bibliotecas nativas",
      "Images for your screen" => "Imágenes para tu pantalla",
      "Download Discord" => "Descargar Discord",
      "Download {}" => "Descargar {}",
      "Download the Sunbird loader" => "Descargar el cargador de Sunbird",
      "Patch and sign" => "Aplicar el parche y firmar",
      "Download and install · {} MB" => "Descargar e instalar · {} MB",
      "Checked for Sunbird · {} MB" => "Comprobado para Sunbird · {} MB",
      "A newer Discord is ready" => "Hay un Discord más reciente listo",
      "A new loader, installed in-app" => "Un cargador nuevo, instalado desde la app",
      "Android's installer has the update. Tap Update there, and Discord restarts on the new \
       version." =>
         "El instalador de Android tiene la actualización. Toca Actualizar ahí y Discord se \
          reinicia con la versión nueva.",
      "Keep Discord open, the installer opens when it is ready." =>
         "Mantén Discord abierto; el instalador se abre cuando está listo.",
      "Tap Update above to install the prerelease loader." =>
         "Toca Actualizar arriba para instalar el cargador prerelease.",
      "Tap Update above to go back to the stable loader." =>
         "Toca Actualizar arriba para volver al cargador estable.",
      "Get Sunbird builds from the prerelease branch before they reach a release. They can break, \
       and switching back is one tap." =>
         "Obtén compilaciones de Sunbird desde la rama prerelease antes de que lleguen a una \
          versión. Pueden fallar, y volver atrás es un toque.",
      "On prerelease builds. Turn this off, then tap Update to go back to Stable." =>
         "Estás en compilaciones prerelease. Desactívalo y toca Actualizar para volver a Stable.",
      "Prerelease builds" => "Compilaciones prerelease",
      "Update channel" => "Canal de actualizaciones",
      "What Sunbird checked" => "Lo que comprobó Sunbird",
      "You have {}" => "Tienes {}",
      "Sunbird's patches and plugin hooks fit this build" =>
         "Los parches y los enganches de complementos de Sunbird encajan en esta versión",
      "Discord's own signature on every file" =>
         "La firma propia de Discord en cada archivo",
      "Each download matches before it installs" =>
         "Cada descarga coincide antes de instalarse",
      "Signed by Discord" => "Firmado por Discord",
      "New loader, and {}" => "Cargador nuevo y {}",
      "Or get the full download from the site" =>
         "O descarga el paquete completo desde el sitio",
      "To update, {}" => "Para actualizar, {}",
      "No Sunbird loader is available for x86_64." =>
         "No hay un cargador de Sunbird disponible para x86_64.",
      "Signed with another key, so this update cannot replace Discord." =>
         "Discord está firmado con otra clave y esta actualización no puede reemplazarlo.",
      "Could not verify the APK's signer, so this update cannot replace Discord." =>
         "No se pudo verificar quién firmó el APK. Esta actualización no puede reemplazar Discord.",
      "Choose a .js or .wasm file" => "Elige un archivo .js o .wasm",
      "Choose a file?" => "¿Elegir un archivo?",
      "Choose file" => "Elegir archivo",
      "{} can read the entire file you choose, including its name." =>
         "{} puede leer todo el archivo que elijas, incluido su nombre.",
      "Save to Downloads?" => "¿Guardar en Descargas?",
      "{} wants to save {} in Downloads. Other apps with access to this folder can read this copy." =>
         "{} quiere guardar {} en Descargas. Otras apps con acceso a esta carpeta pueden leer \
          esta copia.",
      "Language pack ({})" => "Paquete de idioma ({})",

      // The loader's own update
      "Downloading plugins..." => "Descargando los complementos...",
      "Downloading loader..." => "Descargando el cargador...",
      "Downloading Sunbird update..." => "Descargando la actualización de Sunbird...",
      "Signing the update..." => "Firmando la actualización...",
      "Opening Android's installer..." => "Abriendo el instalador de Android...",
      "Self-update failed: {}" => "Error en la autoactualización: {}",
      "Signed with another key, {}" => "Firmado con otra clave, {}",
      "Could not verify the APK's signer, {}" =>
         "No se pudo verificar quién firmó el APK; {}",
      "Download failed: {}" => "Error de descarga: {}",
      "Downloaded loader is invalid" => "El cargador descargado no es válido",
      "Downloaded loader is invalid: {}" =>
         "El cargador descargado no es válido: {}",
      "Split APK install, update from the site" =>
         "Instalación APK dividida; actualiza desde el sitio",
      "repatch Discord in the app that installed it" =>
         "vuelve a parchear Discord en la app que lo instaló",
      "patch a new IPA on sunbird.tools and install it over this one" =>
         "parchea una IPA nueva en sunbird.tools e instálala sobre esta",
      "Discord did not redraw for this change, likely because its own theme is set instead of \
       following the system. New screens show it now, and all of Discord after a restart, which \
       leaving Sunbird's settings offers." =>
         "Discord no se redibujó con este cambio, probablemente porque tiene su propio tema \
          fijado en vez de seguir al sistema. Las pantallas nuevas ya lo muestran, y todo \
          Discord tras reiniciar, que es lo que ofrece salir de los ajustes de Sunbird.",

      // Mobile banners and toasts
      "Sunbird update available" => "Actualización de Sunbird disponible",
      "Plugins updated" => "Complementos actualizados",
      "Updated plugins: {}, tap to update now" =>
         "Complementos actualizados: {}; toca para actualizar ahora",
      "Reloaded: {}" => "Recargados: {}",
      "Build {}, tap to update in-app" =>
         "Compilación {}; toca para actualizar desde la app",
      "Build {}, patch a new IPA on the site" =>
         "Compilación {}; parchea una IPA nueva en el sitio",
      "Build {}, {}" => "Compilación {}, {}",
      "Dismiss" => "Descartar",
      "{}, checked for Sunbird. Tap to update" =>
         "{}, comprobado para Sunbird. Toca para actualizar",
      "Couldn't switch channels: {}" => "No se pudo cambiar de canal: {}",
      "this install cannot switch update channels in-app" =>
         "esta instalación no permite cambiar el canal de actualizaciones desde la app",
      "The file picker failed: {}" => "El selector de archivos falló: {}",
      "Uninstall failed: {}" => "Error al desinstalar: {}",
      "Uninstalled {}" => "Se desinstaló {}",
      "Restored the bundled {}" => "Se restauró el {} incluido",
      "Installed {}" => "Se instaló {}",
      "Installed {} over the bundled one" => "Se instaló {} sobre el incluido",
      "Updated {} {} → {}" => "Se actualizó {} {} → {}",
      "Reinstalled {} {}" => "Se reinstaló {} {}",
      "Updated {}" => "Se actualizó {}",
      "{}. It is on the Sunbird page now." =>
         "{}. Ya está en la página de Sunbird.",
      "Imported {}" => "Importación completada: {}",
      "Updated {}, but not shown: {}" => "Se actualizó {}, pero no se muestra: {}",
      "Failed: {}" => "Error: {}",

      // Mobile plugin pages
      "Reaches" => "Acceso",
      "its own settings and storage only" =>
         "solo sus propios ajustes y almacenamiento",
      "running" => "en ejecución",
      "off" => "desactivado",
      "failed" => "falló",
      "This plugin's code is not available" =>
         "El código de este complemento no está disponible",
      "This plugin is {} KB, too large to edit here" =>
         "Este complemento ocupa {} KB, demasiado grande para editarlo aquí",
      "Loading the plugin list..." => "Cargando la lista de complementos...",
      "The plugin list did not load: {}" =>
         "La lista de complementos no se cargó: {}",
      "No plugins found" => "No se encontraron complementos",
      "Plugin updates" => "Actualizaciones de complementos",
      "{} has an update" => "{} tiene una actualización",
      "{} and {} have updates" => "{} y {} tienen actualizaciones",
      "{}, {} and {} more have updates" =>
         "{}, {} y {} más tienen actualizaciones",
      "Plugin list" => "Lista de complementos",
      "Copy your plugin list" => "Copiar tu lista de complementos",
      "Import a sunbird-plugins.json" => "Importar un archivo sunbird-plugins.json",
      "From a repository" => "Desde un repositorio",
      "owner/repo or an https:// index URL" => "propietario/repositorio o URL https:// del índice",
      "Sunbird does not review plugins from repositories. Add only those of people you trust." =>
         "Sunbird no revisa los complementos de los repositorios. Añade solo los de personas de \
          confianza.",
      "Adding the repository..." => "Añadiendo el repositorio...",
      "Added repository {}." => "Repositorio {} añadido.",
      "Removed repository {}." => "Repositorio {} eliminado.",
      "From Sunbird" => "Desde Sunbird",
      "Filter plugins" => "Filtrar complementos",
      "Not Installed" => "No instalados",
      "No enabled plugins" => "No hay complementos activados",
      "No disabled plugins" => "No hay complementos desactivados",
      "Every listed plugin is installed" =>
         "Todos los complementos de la lista están instalados",
      "From a URL" => "Desde una URL",
      "From a file" => "Desde un archivo",
      "Staff unlock" => "Desbloqueo de staff",
      "Grant the staff flag to unlock Discord experiments" =>
         "Concede la insignia de staff para desbloquear los experimentos de Discord",
      "Unlock Discord's staff settings and developer tools; relaunch Discord to apply" =>
         "Desbloquea los ajustes de staff y las herramientas de desarrollador de Discord; \
          reinicia Discord para aplicarlo",
      "Remote debug shell" => "Shell de depuración remoto",
      "Listen on 127.0.0.1:4242 for ADB eval, logs & plugin hot-reload (adb forward tcp:4242 \
       tcp:4242)" =>
         "Escucha en 127.0.0.1:4242 para eval por ADB, registros y recarga en caliente de \
          complementos (adb forward tcp:4242 tcp:4242)",
      "Gateway hooks" => "Enganches del gateway",
      "Hook library" => "Biblioteca de enganches",
      "vtable slot swap" => "intercambio de ranura de vtable",
      "Sunbird {}" => "Sunbird {}",
      "{} (Unsupported)" => "{} (no compatible)",

      // Mobile themes
      "Install from a link" => "Instalar desde un enlace",
      "Import a theme" => "Importar un tema",
      "Import an icon pack" => "Importar un paquete de iconos",
      "Import a file or ZIP" => "Importar un archivo o ZIP",
      "Search themes and icon packs" => "Buscar temas y paquetes de iconos",
      "No themes or icon packs yet" => "Aún no hay temas ni paquetes de iconos",
      "No themes or icon packs found" => "No se encontraron temas ni paquetes de iconos",
      "Import a file" => "Importar un archivo",
      "Import from a link" => "Importar desde un enlace",
      "No themes yet" => "Aún no hay temas",
      "Theming is off" => "Los temas están desactivados",
      "Colors set" => "Colores aplicados",
      "Restart to finish" => "Reinicia para terminar",
      "Discord's own colors" => "Los colores propios de Discord",
      "{} dark, {} light of {}" => "{} oscuros y {} claros de {}",
      "light theme" => "tema claro",
      "dark themes" => "temas oscuros",
      "This theme has no colors for Discord's {}, so Discord shows its own." =>
         "Este tema no tiene colores para {} de Discord, así que Discord muestra los suyos.",
      "{}. Discord keeps its own colors, and everything else works as before." =>
         "{}. Discord conserva sus propios colores y todo lo demás funciona como antes.",

      // The progress steps
      "done" => "listo",
      "working…" => "trabajando…",
      "{} s left" => "quedan {} s",
      "{} min left" => "quedan {} min",
      "{} of {}" => "{} de {}",

      // Mobile runtime console
      "Evaluate JavaScript" => "Ejecutar JavaScript",
      "Log, newest first" => "Registro, lo más reciente primero",
      "Nothing logged yet" => "Aún no hay nada registrado",
      _ => return None,
   })
}

#[cfg(test)]
mod tests {
   use super::{
      Language,
      REPOSITORY_WARNING,
      fill,
      plugins,
      translate,
   };

   #[test]
   fn a_missing_translation_keeps_the_english_text() {
      for language in [Language::English, Language::Spanish, Language::Russian] {
         assert_eq!(translate(language, "Unlisted {}"), "Unlisted {}");
      }
      assert_eq!(translate(Language::Russian, "Language"), "Язык");
   }

   #[test]
   fn plugin_permissions_have_localized_labels_and_summaries() {
      use crate::permissions::Permission;

      for permission in [
         Permission::Links,
         Permission::Files,
         Permission::FilePicker,
         Permission::Ipc,
      ] {
         for key in [permission.label(), permission.summary()] {
            assert!(super::spanish(key).is_some(), "{key}");
            assert!(super::russian::russian(key).is_some(), "{key}");
         }
      }
   }

   #[test]
   fn repository_warning_keeps_the_source_and_trust_advice_in_both_layouts() {
      for (language, advice) in [
         (Language::English, "Add it only if"),
         (Language::Spanish, "Añade el repositorio solo si"),
         (Language::Russian, "Добавляйте репозиторий, только если"),
      ] {
         for separator in [" ", "\n\n"] {
            let message = fill(translate(language, REPOSITORY_WARNING), &["owner/repo", separator]);
            assert!(message.contains("owner/repo"));
            assert!(message.contains(&format!("{separator}{advice}")));
            assert!(!message.contains("{}"));
         }
      }
   }

   #[test]
   fn repository_counts_follow_the_selected_language() {
      assert_eq!(plugins(Language::English, 1), "1 plugin");
      assert_eq!(plugins(Language::English, 2), "2 plugins");
      assert_eq!(plugins(Language::Spanish, 1), "1 complemento");
      assert_eq!(plugins(Language::Spanish, 2), "2 complementos");
      for (count, noun) in [
         (0, "плагинов"),
         (1, "плагин"),
         (2, "плагина"),
         (4, "плагина"),
         (5, "плагинов"),
         (11, "плагинов"),
         (14, "плагинов"),
         (21, "плагин"),
         (22, "плагина"),
         (111, "плагинов"),
         (114, "плагинов"),
      ] {
         assert_eq!(plugins(Language::Russian, count), format!("{count} {noun}"));
      }
   }
}
