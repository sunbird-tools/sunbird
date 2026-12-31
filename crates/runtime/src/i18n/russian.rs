/// The Russian table: English string, then the same text with the same `{}`
/// placeholders in the same order.
#[expect(
   clippy::too_many_lines,
   clippy::match_same_arms,
   reason = "one arm per string, and a translation may repeat the English one"
)]
pub(super) fn russian(english: &str) -> Option<&'static str> {
   Some(match english {
      "Could not save Sunbird's settings: {}" => "Не удалось сохранить настройки Sunbird: {}",
      "Chat" => "Чат",
      "Expand long drafts" => "Расширять поле ввода",
      "Use the full width below plugin buttons when your message wraps." => "Растягивать поле ввода под кнопками плагинов, когда сообщение занимает несколько строк.",
      "Download the newest Sunbird loader and update plugins each time the launcher starts Discord." => "Скачивать последнюю версию загрузчика Sunbird и обновлять плагины при каждом запуске Discord.",
      "Theme or icon pack link (https://...)" => "Ссылка на тему или набор значков (https://...)",
      "Install from File or ZIP" => "Установить из файла или ZIP",
      "Icon packs" => "Наборы значков",
      "No themes or icon packs yet" => "Пока нет тем и наборов значков",
      "No themes or icon packs found" => "Темы и наборы значков не найдены",
      "{}. Find it in Plugins." => "{}. Откройте раздел «Плагины».",
      "General" => "Основные",
      "Expand message box" => "Расширять поле ввода",
      "Move the message box above plugin buttons when text no longer fits beside them" => "Переносить поле ввода над кнопками плагинов, когда текст перестаёт помещаться рядом с ними",
      "App icon" => "Значок приложения",
      "Icon" => "Значок",
      "Discord's" => "Стандартный",
      "Custom image" => "Своё изображение",
      "Choose image" => "Выбрать изображение",
      "Use Discord's icon" => "Вернуть значок Discord",
      "The installed APK could not be read." => "Не удалось прочитать установленный APK.",
      "This Discord is signed with another key, so pick the icon in the app that patched it." =>
         "Эта версия Discord подписана другим ключом. Выберите значок в приложении, в котором \
          вы применили патч.",
      "Discord is installed from split APKs. Patch it into one APK on the site to change its \
       icon here." =>
         "Discord установлен из нескольких APK. Чтобы менять значок здесь, соберите на сайте \
          один APK с патчем.",
      "Installed Discord" => "Установленная версия Discord",
      "Changing the icon, Android's installer opens when it is ready." => "Меняем значок. Затем откроется установщик Android.",
      "Android's installer has it. Tap Update there, then open Discord again." => "В установщике Android нажмите «Обновить», затем снова откройте Discord.",
      "To go back to Discord's icon, patch Discord again without one." => "Чтобы вернуть значок Discord, соберите приложение заново без своего значка.",
      // First launch
      "Welcome to Sunbird" => "Добро пожаловать в Sunbird!",
      "Sunbird is running inside Discord. Choose how it starts; you can change this \
       any time in User Settings -> Sunbird -> General." =>
         "Sunbird уже работает в Discord. Выберите параметры запуска. Их можно изменить в \
          разделе «Настройки пользователя → Настройки Sunbird → Основные».",

      // General
      "Language" => "Язык",
      "Follow Discord" => "Как в Discord",
      "The language Sunbird's settings use. Following Discord changes with Discord's language." =>
         "Язык настроек Sunbird. Если выбрать «Как в Discord», язык будет меняться вместе с \
          языком Discord.",
      "Developer" => "Разработка",
      "Startup" => "Запуск",
      "Staff Unlock" => "Настройки сотрудников Discord",
      "Unlock Discord staff-only settings, experiments, and internal developer menus." =>
         "Открыть доступ к настройкам, экспериментам и внутренним меню разработчика для \
          сотрудников Discord.",
      "Developer Mode" => "Режим разработчика",
      "Unlock unsupported options such as installing any Windows Discord build from manifests. \
       You will not receive support while this is enabled." =>
         "Открыть неподдерживаемые функции, включая установку любой сборки Discord для Windows \
          из манифестов. В этом режиме техподдержка недоступна.",
      "Runtime Console & DevTools" => "Консоль и инструменты разработчика",
      "Evaluate JavaScript in QuickJS and view live runtime logs ({})." =>
         "Выполняйте JavaScript в QuickJS и следите за журналом событий в реальном времени \
          ({}).",
      "Open DevTools" => "Открыть DevTools",
      "Plugins are off for this start. Restart to load them again." =>
         "Плагины отключены на один запуск. Перезапустите Discord, чтобы снова их загрузить.",
      "Restart Normally" => "Обычный перезапуск",
      "Restart Without Plugins" => "Перезапустить без плагинов",
      "Restart Discord with every plugin off for one start, to find one that crashes or freezes \
       it. Your plugin choices are kept." =>
         "Отключить все плагины на один запуск, чтобы найти причину сбоев или зависаний Discord. \
          Выбранные плагины сохранятся.",
      "Safe Mode" => "Безопасный режим",
      "Start Sunbird on login" => "Запускать Sunbird при входе в систему",
      "Open Discord with Sunbird when you sign in to your computer." =>
         "Открывать Discord вместе с Sunbird при входе в систему.",
      "Start minimized on login" => "Запускать свёрнутым при входе в систему",
      "Open Discord in the system tray when Sunbird starts at Windows sign-in." =>
         "При входе в Windows запускать Discord в области уведомлений.",
      "Auto-update Sunbird on launch" => "Обновлять Sunbird при запуске",
      "Download the newest Sunbird loader each time the launcher starts Discord." =>
         "При каждом запуске Discord через лаунчер скачивать последнюю версию загрузчика Sunbird.",
      "Patch Health" => "Состояние патчей",
      "Some features did not hook on this Discord build and are off: {}. The rest of Sunbird \
       works." =>
         "В этой сборке Discord не удалось подключить некоторые функции, поэтому они отключены: \
          {}. Остальные функции Sunbird работают.",
      "Sunbird Updates" => "Обновления Sunbird",
      "Checking which Discord build Prerelease needs..." =>
         "Проверяем, какая сборка Discord нужна для канала Prerelease…",
      "Get Sunbird builds from the prerelease branch before they reach a release. They can break: \
       if one won't start, run Sunbird's installer or launcher with --channel stable." =>
         "Получать сборки Sunbird из ветки prerelease до официального выпуска. Возможны сбои. \
          Если приложение не откроется, запустите установщик или лаунчер Sunbird с параметром \
          --channel stable.",
      "On the prerelease channel (build {}). Turn this off to go back to Stable." =>
         "Выбран канал Prerelease (сборка {}). Отключите его, чтобы вернуться на Stable.",
      "On {} until Discord restarts, then {}." =>
         "До перезапуска Discord используется канал {}, затем будет выбран {}.",
      "Prerelease Channel" => "Канал Prerelease",
      "Restart Needed" => "Требуется перезапуск",
      "The launcher fetches Sunbird from {} when it starts Discord again." =>
         "При следующем запуске Discord лаунчер загрузит Sunbird из канала {}.",
      "Restart Discord" => "Перезапустить Discord",
      "Download" => "Скачать",
      "Cancel" => "Отмена",
      "Downloading Discord {} for Prerelease" => "Загрузка Discord {} для канала Prerelease",
      "Channel not switched" => "Канал не изменён",
      "Couldn't check which Discord build {} needs ({}). Sunbird stays on Stable; try again \
       when you're online." =>
         "Не удалось проверить, какая сборка Discord нужна для канала {} ({}). Sunbird остаётся \
          на Stable. Повторите попытку, когда появится подключение к сети.",
      "{}'s discord.json has no valid Discord version." =>
         "В файле discord.json канала {} не указана корректная версия Discord.",
      "Sunbird can't read which Discord build is installed, so it can't check it against \
       Discord {}, which {} needs." =>
         "Sunbird не удалось определить установленную сборку Discord и сравнить её с версией {}, \
          которая нужна для канала {}.",
      "Prerelease needs Discord {}, and Sunbird can only update a Discord that install-discord.sh \
       installed. Update this one to {} first, or install it with `{}`." =>
         "Для канала Prerelease нужен Discord {}. Sunbird обновляет только версии, установленные \
          через install-discord.sh. Сначала обновите Discord до {} или установите его командой \
          `{}`.",
      "Prerelease needs Discord {}. Update Discord to {} or newer first (Discord's own updater \
       does), then turn this on again." =>
         "Для канала Prerelease нужен Discord {}. Обновите Discord до версии {} или новее через \
          встроенное обновление и снова включите этот канал.",
      "A Discord download is running. Turn this on again once it's done." =>
         "Discord уже загружается. Включите эту настройку после завершения загрузки.",
      "A Discord download is running. Try again once it's done." =>
         "Discord уже загружается. Повторите попытку после завершения загрузки.",
      "Discord {} is downloaded. Restart Discord to install it." =>
         "Discord {} загружен. Перезапустите Discord для установки.",
      "Discord {} is downloaded. Restart Discord to install it with Sunbird {}." =>
         "Discord {} загружен. Перезапустите Discord, чтобы установить его вместе с Sunbird \
          {}.",
      "Couldn't save the channel: {}" => "Не удалось сохранить канал: {}",
      "{} The download was removed." => "{} Загруженные данные удалены.",
      "Discord {} didn't download: {}. Sunbird stays on Stable." =>
         "Не удалось загрузить Discord {}: {}. Sunbird остаётся на Stable.",
      "Stable is tested with Discord {}, older than the installed {}, so some features may be \
       off until Stable catches up. Sunbird never downgrades Discord." =>
         "Канал Stable проверен с Discord {}, а у вас установлена более новая версия {}. До \
          обновления Stable некоторые функции могут не работать. Sunbird никогда не понижает \
          версию Discord.",
      "Enable Sunbird Developer Mode?" => "Включить режим разработчика Sunbird?",
      "No support while enabled" => "В этом режиме техподдержка недоступна",
      "Developer Mode unlocks unsupported tools such as installing unverified or older Discord \
       builds from manifests. Builds installed this way can break Sunbird patches or crash \
       Discord.\n\nYou will not receive support while Developer Mode is enabled." =>
         "В режиме разработчика доступны неподдерживаемые инструменты, включая установку \
          непроверенных и старых сборок Discord из манифестов. Из-за таких сборок патчи Sunbird \
          могут перестать работать, а Discord может аварийно завершиться.\n\nПока включён режим \
          разработчика, техподдержка недоступна.",
      "Enable Developer Mode" => "Включить режим разработчика",
      "Discord Manifest Builds" => "Сборки Discord из манифестов",
      "Fetching live Discord manifests (canary, development, ptb, stable) and Sunbird's pinned \
       build..." =>
         "Загружаем актуальные манифесты Discord (canary, development, ptb, stable) и сборку, \
          выбранную Sunbird…",
      "Loading..." => "Загрузка…",
      "Developer Mode: select any Discord build from live manifests (including downgrades and \
       channel switches) or enter a custom channel and version." =>
         "Режим разработчика. Выберите сборку Discord из актуальных манифестов или укажите канал \
          и версию вручную. Можно сменить канал или установить более раннюю версию.",
      "Working..." => "Выполняется…",
      "Install" => "Установить",
      "Custom..." => "Указать вручную…",
      "Refresh" => "Обновить",
      "Select build" => "Выберите сборку",
      "A Discord download is already in progress." => "Загрузка Discord уже идёт.",
      "A Discord download is already running." => "Discord уже загружается.",
      "Discord {} is installed." => "Установлен Discord {}.",
      "{} and {}" => "{} и {}",
      "Discord {} is installed, a build Sunbird {} is tested with." =>
         "Установлен Discord {}. С этой сборкой проверена версия Sunbird {}.",
      " Sunbird runs its {} loader on it." => " На ней Sunbird использует загрузчик {}.",
      "Discord {} is installed. Sunbird {} is tested with {}, so some features may be off.{}" =>
         "Установлен Discord {}. Sunbird {} проверен с версией {}, поэтому некоторые функции \
          могут быть недоступны.{}",
      "Sunbird {} is tested with Discord {}." => "Sunbird {} проверен с Discord {}.",
      "Checking for the Discord build Sunbird supports..." =>
         "Ищем сборку Discord, которую поддерживает Sunbird…",
      "Discord {} is up to date." => "Установлена актуальная версия Discord {}.",
      "{} Sunbird updates Discord when it was installed with `curl -fsSL \
       https://assets.sunbird.tools/plugins/install-discord.sh | sh`. An AppImage can't be \
       updated in place." =>
         "{} Sunbird обновляет Discord, если он установлен командой `curl -fsSL \
          https://assets.sunbird.tools/plugins/install-discord.sh | sh`. Обновить AppImage на \
          месте нельзя.",
      "{} Discord's own updater picks this install's builds, so Sunbird can't keep it \
       on one it has tested." =>
         "{} Версию выбирает встроенная система обновления Discord, поэтому Sunbird не может \
          закрепить проверенную сборку.",
      "{} Discord {} is a {} MB download." => "{} Для загрузки Discord {} потребуется {} МБ.",
      "Downloading {}: {} of {} MB ({} MB/s)" => "Загрузка {}: {} из {} МБ ({} МБ/с)",
      "Checked. Unpacking {}..." => "Проверка завершена. Распаковываем {}…",
      "{} is downloaded. Restart Discord to install it." =>
         "Версия {} загружена. Перезапустите Discord для установки.",
      "Discord update failed: {}" => "Не удалось обновить Discord: {}",
      "Waiting for the Discord download..." => "Ожидание загрузки Discord…",
      "Downloading Discord {} ({} MB)..." => "Загрузка Discord {} ({} МБ)…",
      "Enter '<channel> <version>', e.g. 'canary 2.0.100809'." =>
         "Введите «<канал> <версия>», например «canary 2.0.100809».",
      "Unknown channel '{}'. Use canary, development, ptb, or stable." =>
         "Неизвестный канал «{}». Выберите canary, development, ptb или stable.",
      "Invalid version '{}'. Use a dotted version like 2.0.100809 or 2.0.1." =>
         "Некорректная версия «{}». Укажите версию через точки, например 2.0.100809 или 2.0.1.",
      "No manifest build is selected." => "Сборка из манифеста не выбрана.",
      "Couldn't restart Discord: {}" => "Не удалось перезапустить Discord: {}",
      "Could not save Sunbird's startup settings: {}" =>
         "Не удалось сохранить настройки запуска Sunbird: {}",
      "Channel & version (e.g. canary 2.0.100809 or development 2.0.1)" =>
         "Канал и версия (например, canary 2.0.100809 или development 2.0.1)",
      "Checking..." => "Проверка…",
      "Check Again" => "Проверить снова",
      "Try Again" | "Retry" => "Повторить",
      "Sunbird Discord Server" => "Сервер Sunbird в Discord",
      "Get help, report bugs, and follow new releases." =>
         "Получайте помощь, сообщайте об ошибках и следите за выходом новых версий.",
      "Join Server" => "Вступить на сервер",
      "Checking for updates..." => "Проверяем обновления…",
      "Sunbird {} is ready. Restart to apply it." =>
         "Sunbird {} готов к установке. Перезапустите приложение, чтобы применить обновление.",
      "Restart Sunbird" => "Перезапустить Sunbird",
      "Sunbird {} was installed, but the restart did not load it: {}." =>
         "Sunbird {} установлен, но при перезапуске новая версия не загрузилась: {}.",
      "Apply Updates" => "Применить обновления",
      "Plugin updates ready: {}" => "Доступны обновления плагинов: {}",
      "Plugin updates ready: {} · {}" => "Доступны обновления плагинов: {} · {}",
      " (restart to apply)" => " (перезапустите для применения)",
      " (restart to update)" => " (перезапустите для обновления)",
      "Plugin updates ready: {} · Sunbird {} available{}" =>
         "Доступны обновления плагинов: {} · Доступен Sunbird {}{}",
      "Sunbird {} is available." => "Доступен Sunbird {}.",
      "Sunbird {} is available — restart Sunbird to update." =>
         "Доступен Sunbird {}. Перезапустите Sunbird для обновления.",
      "Check for Updates" => "Проверить обновления",
      "Development build: loader updates are off" =>
         "Сборка для разработки: обновления загрузчика отключены",
      "Development build ({}): loader updates are off" =>
         "Сборка для разработки ({}): обновления загрузчика отключены",
      "Sunbird {} is up to date." => "Установлена актуальная версия Sunbird {}.",
      "Sunbird is up to date" => "Установлена актуальная версия Sunbird",
      "{}. Plugins are up to date." => "{}. Все плагины обновлены.",
      "Plugins are up to date" => "Все плагины обновлены",
      "Sunbird {} is up to date (build {})." =>
         "Установлена актуальная версия Sunbird {} (сборка {}).",
      "{}. Sunbird {} (build {})." => "{}. Sunbird {} (сборка {}).",

      // Page shell
      "v{} · No plugins installed yet" => "v{} · Плагины пока не установлены",
      "v{} · {} of {} plugins on" => "v{} · Включено плагинов: {} из {}",
      "Reload All" => "Перезагрузить все",
      "patch" => "патч",
      "patches" => "патчей",
      "{} {} off on this Discord build" => "В этой сборке Discord отключено: {} {}",
      "Safe mode: plugins off" => "Безопасный режим: плагины отключены",
      "Restart to apply" => "Перезапустите для применения",
      "Update available" => "Доступно обновление",
      "Plugins" => "Плагины",
      "Themes" => "Темы",
      "Plugin Catalog" => "Каталог плагинов",
      "Updater" => "Обновления",
      "Show All" => "Все",
      "Show Enabled" => "Включённые",
      "Show Disabled" => "Отключённые",
      "Desktop Ready" => "Для компьютера",
      "Partial Desktop Support" | "Partial desktop support" => "Частичная поддержка на компьютере",
      "Unsupported" => "Не поддерживается",
      "Partial Desktop" => "Частичная поддержка",

      // Plugins
      "Open Plugin Catalog to install plugins." => "Чтобы установить плагины, откройте каталог.",
      "No plugins match the current filters." => "Под эти фильтры не подходит ни один плагин.",
      "Install from URL" => "Установить по ссылке",
      "Install from File" => "Установить из файла",
      "Open Plugins Folder" => "Открыть папку плагинов",
      "Open Themes Folder" => "Открыть папку тем",
      "Import Plugin List" => "Импортировать список плагинов",
      "Export Plugin List" => "Экспортировать список плагинов",
      "Copied your plugin list, paste it into {} to share it" =>
         "Список плагинов скопирован. Чтобы поделиться им, вставьте его в файл {}.",
      "Copied your plugin list, save it as {} to share it" =>
         "Список плагинов скопирован. Чтобы поделиться им, сохраните его в файле {}.",
      "Export failed: {}" => "Не удалось экспортировать список: {}",
      "Import failed: {}" => "Не удалось импортировать список: {}",
      "Import plugin list?" => "Импортировать список плагинов?",
      "Sets the switches and settings of the {} plugins the list names to match it." =>
         "Настройки и состояние переключателей будут взяты из списка. Плагинов в списке: {}.",
      "Installs {} from Sunbird's catalog." =>
         "Из каталога Sunbird будут установлены следующие плагины: {}.",
      "Import" => "Импортировать",
      ", installed {}" => ", установлены: {}",
      ". Not in the catalog: {}" => ". Нет в каталоге: {}",
      ". Could not install {}" => ". Не удалось установить: {}",
      ". Skipped {} settings" => ". Пропущено настроек: {}",
      "Enable All" => "Включить все",
      "Disable All" => "Отключить все",
      "Broken on this Discord build" => "Не работает в этой сборке Discord",
      "Nothing here" => "Здесь пока пусто",

      // Catalog
      "Add Repository" | "Add repository" => "Добавить репозиторий",
      "Remove Repository" | "Remove repository" => "Удалить репозиторий",
      "Add this repository?" => "Добавить этот репозиторий?",
      "Unreviewed plugins" => "Непроверенные плагины",
      "Plugins from {} run inside Discord as you: they can read your messages, send messages and \
       change your account. Sunbird does not review them.{}Add it only if you trust whoever runs \
       it." =>
         "Плагины из {} действуют в Discord от вашего имени. Они могут читать и отправлять \
          сообщения и изменять вашу учётную запись. Sunbird не проверяет эти плагины.{}Добавляйте \
          репозиторий, только если доверяете его владельцу.",
      "Fetching catalog..." => "Загрузка каталога…",
      "Loading official plugins from assets.sunbird.tools." =>
         "Загружаем официальные плагины с assets.sunbird.tools.",
      "Could not reach catalog" => "Каталог недоступен",
      "Plugin Repositories" => "Репозитории плагинов",
      "Sunbird does not review plugins from these. Install only from people you trust." =>
         "Sunbird не проверяет плагины из этих репозиториев. Устанавливайте плагины только от \
          авторов, которым доверяете.",
      "{} plugin{}" => "{} плагин{}",
      "Could not load: {}" => "Не удалось загрузить: {}",
      "Remove" | "Delete" => "Удалить",
      " · Note: " => " · Примечание: ",
      "Unofficial repository: {}" => "Сторонний репозиторий: {}",
      "Reinstall" => "Переустановить",
      "Hide Installed" => "Скрыть установленные",
      "Show Installed" => "Показать установленные",

      // A plugin's page
      "About" => "Сведения",
      "Settings" => "Настройки",
      "Turn the plugin on to change them." => "Включите плагин, чтобы изменить его настройки.",
      "v{} by {}" => "v{} · Автор: {}",
      "By {}" => "Автор: {}",
      "No permissions" => "Нет разрешений",
      "Reaches {}" => "Доступ: {}",
      "Unsupported on this platform" => "Не поддерживается на этой платформе",
      "Not working on this Discord build: {}" => "Не работает в этой сборке Discord: {}",
      "Error: {}" => "Ошибка: {}",
      "Edit Code" => "Изменить код",
      "Reload" => "Перезагрузить",
      "This uninstalls the plugin. If it replaced a bundled plugin, the bundled version will be \
       restored." =>
         "Плагин будет удалён. Если он заменил встроенный плагин, встроенная версия будет \
          восстановлена.",
      "Failed to remove {}: {}" => "Не удалось удалить {}: {}",
      "Run" => "Выполнить",
      "Not set" => "Не задано",
      "Set" => "Задано",
      "Clear" => "Очистить",
      "Input unavailable" => "Поле ввода недоступно",
      "Enter a new value" => "Введите новое значение",
      "Recording..." => "Запись...",
      "Edit Keybind" => "Изменить сочетание",
      "Stop Recording" => "Остановить запись",
      "Edit" => "Изменить",
      "None" => "Ничего не выбрано",
      "{} and {} more" => "{} и ещё {}",
      "Edit Plugin · {}" => "Редактор плагина · {}",
      "Copy Source" => "Копировать код",
      "Preview" => "Предпросмотр",
      "Save & Reload" => "Сохранить и перезагрузить",
      "Copied plugin source" => "Код плагина скопирован",
      "Copy failed: {}" => "Не удалось скопировать: {}",
      "Could not read text field" | "Could not read the text field" =>
         "Не удалось прочитать текстовое поле",
      "Not saved: {}" => "Не сохранено: {}",
      "Not saved, it failed to start: {}" =>
         "Не удалось запустить плагин. Изменения не сохранены: {}",
      "Save failed: {}" => "Ошибка сохранения: {}",
      "Saved & reloaded {}" => "Плагин {} сохранён и перезагружен",
      "Search for a plugin..." => "Поиск плагина…",
      "// Plugin JavaScript source..." => "// Код плагина на JavaScript…",
      "Native TextArea could not be resolved on this Discord build." =>
         "В этой сборке Discord не найден встроенный элемент TextArea.",
      "Native TextInput could not be resolved on this Discord build." =>
         "В этой сборке Discord не найден встроенный элемент TextInput.",
      "Close" => "Закрыть",
      "Install Plugin" => "Установить плагин",
      "Install Plugin from URL" => "Установить плагин по ссылке",
      "Paste an https:// URL pointing to a Sunbird .js or .wasm plugin." =>
         "Вставьте ссылку https:// на плагин Sunbird в формате .js или .wasm.",
      "Could not read URL field" => "Не удалось прочитать поле ссылки",
      "Enter an https:// link to a plugin .js file" =>
         "Введите ссылку https:// на файл плагина .js",
      "Downloading and installing plugin..." => "Загрузка и установка плагина…",
      "Save" => "Сохранить",
      "Send" => "Отправить",
      "Add" => "Добавить",

      // Themes
      "Custom Color" => "Свой цвет",
      "Background color" => "Цвет фона",
      "Use the gear to pick a color for light and dark mode." =>
         "Нажмите на шестерёнку, чтобы выбрать цвет для светлого и тёмного режимов.",
      "Import Theme (.css, .json, .zip) or Icon Pack (.json)" =>
         "Импорт темы (.css, .json, .zip) или набора значков (.json)",
      "Themes and Icon Packs" => "Темы и наборы значков",
      "Import a .theme.css file or link, or put one in the themes folder." =>
         "Добавьте файл .theme.css с устройства, по ссылке или через папку тем.",
      "One theme shows at a time. Turning it off brings back Discord's colors." =>
         "Одновременно работает одна тема. Отключите её, чтобы вернуть цвета Discord.",
      "This Discord build can't be themed, so themes can be managed but not shown." =>
         "В этой сборке Discord можно управлять темами, но их оформление не отображается.",
      "Theme {} on" => "Тема «{}» включена",
      "Theme {} off" => "Тема «{}» отключена",
      "Theme {} is off" => "Тема «{}» уже отключена",
      "Deleted {}, but its settings stay in themes.json for now: {}" =>
         "Файл {} удалён, но его настройки пока остались в themes.json: {}",
      "Deleted {}" => "Файл {} удалён",
      "Delete {}?" | "Remove {}?" => "Удалить {}?",
      "The file is removed from the themes folder. Import it again to get it back." =>
         "Файл будет удалён из папки тем. Чтобы вернуть тему, импортируйте её заново.",
      "Not imported: {}" => "Ошибка импорта: {}",
      "Updated" => "Обновлена тема",
      "Imported" => "Импортирована тема",
      "{} {}" => "{} {}",
      "Reading {}: {}" => "Ошибка чтения {}: {}",
      "Theme link (https://.../name.theme.css)" => "Ссылка на тему (https://.../name.theme.css)",
      "Theme links must start with https://" => "Ссылка на тему должна начинаться с https://",
      "Downloading the theme: {}" => "Ошибка загрузки темы: {}",
      "Downloading the theme: HTTP {}" => "Ошибка загрузки темы: HTTP {}",
      "Theme settings need Discord's dialogs, which this build doesn't have" =>
         "Для настройки тем нужны диалоговые окна Discord. В этой сборке они недоступны.",
      "{} has no settings" => "У темы «{}» нет настроек",
      "{} was deleted" => "Файл {} был удалён",
      "Saving {}'s settings: {}" => "Ошибка сохранения настроек темы «{}»: {}",
      "Changes show right away and stay with this theme." =>
         "Изменения применяются сразу и сохраняются для этой темы.",
      "Reset" => "Сбросить",
      "Done" => "Готово",
      "{} (this Discord build can't edit it here)" =>
         "{} (в этой сборке Discord здесь нельзя изменить значение)",
      "by {}" => "автор: {}",

      // Toasts and dialogs opened from the settings
      "Could not remove repository: {}" => "Не удалось удалить репозиторий: {}",
      "Could not read source for {}" => "Не удалось прочитать исходный код {}",
      "Install failed: {}" => "Ошибка установки: {}",
      "Plugin repository: an https:// index URL or a GitHub owner/repo" =>
         "Репозиторий плагинов: ссылка https:// на индекс или владелец/репозиторий на GitHub",
      "Added repository {}" => "Добавлен репозиторий {}",
      "Could not add repository: {}" => "Не удалось добавить репозиторий: {}",
      "{} is no longer in that repository" => "В этом репозитории больше нет {}",
      "Prerelease needs Discord {} ({} MB)" => "Для канала Prerelease нужен Discord {} ({} МБ)",
      "Discord {} is installed. Sunbird stays on Stable until Discord {} is downloaded and \
       checked, and the next restart installs both." =>
         "Установлен Discord {}. Sunbird останется на Stable, пока не завершится загрузка и \
          проверка Discord {}. Обе версии будут установлены при следующем перезапуске.",
      "Discord update failed" => "Не удалось обновить Discord",
      "Discord update for Sunbird {}" => "Обновление Discord для Sunbird {}",
      "Discord {} is ready to download ({} MB). Sunbird is tested with this build, and the next \
       restart installs it." =>
         "Доступен Discord {} ({} МБ). Sunbird проверен с этой сборкой. Она будет установлена \
          при следующем перезапуске.",
      "Downloading Discord {}" => "Загрузка Discord {}",
      "Its progress shows in {}." => "Ход загрузки виден в разделе «{}».",
      "{} Download it from {}." => "{} Скачайте из раздела «{}».",
      "{} is ready" => "Можно установить {}",
      "Restart Discord to install it with the Sunbird update. Later installs both the next time \
       Discord starts." =>
         "Перезапустите Discord, чтобы установить эту версию вместе с обновлением Sunbird. Если \
          выбрать «Позже», оба обновления установятся при следующем запуске Discord.",
      "Restart Discord to install it. Later installs it the next time Discord starts." =>
         "Перезапустите Discord для установки. Если выбрать «Позже», обновление установится при \
          следующем запуске Discord.",
      "Restart Discord from {} to install it." =>
         "Для установки перезапустите Discord из раздела «{}».",
      "User Settings -> Sunbird -> Updater" =>
         "Настройки пользователя → Настройки Sunbird → Обновления",
      "Later" => "Позже",
      "Restart" => "Перезапустить",
      "Switch to Stable" => "Перейти на Stable",
      "Sunbird Prerelease needs Discord {}" => "Для Sunbird Prerelease нужен Discord {}",
      "It's downloaded. Restart Discord to install it, or switch back to Stable." =>
         "Загрузка завершена. Перезапустите Discord для установки или вернитесь на Stable.",
      "Discord {} is installed. {} Or switch back to Stable." =>
         "Установлен Discord {}. {} Также можно вернуться на Stable.",
      "Sunbird Prerelease needs Discord {} ({} MB)" =>
         "Для Sunbird Prerelease нужен Discord {} ({} МБ)",
      "Discord {} is installed, and this prerelease is tested with {}. Download it, or switch \
       back to Stable." =>
         "Установлен Discord {}, а эта предварительная версия проверена с Discord {}. Скачайте \
          проверенную сборку или вернитесь на Stable.",
      " 1 patch is off on this Discord build." => " В этой сборке Discord отключён один патч.",
      " {} patches are off on this Discord build." =>
         " В этой сборке Discord отключено патчей: {}.",
      "Discord {} isn't tested with this prerelease" =>
         "Discord {} не проверялся с этой предварительной версией",
      "Some features may be off. Sunbird Prerelease is tested with Discord {}.{}" =>
         "Некоторые функции могут быть недоступны. Sunbird Prerelease проверен с Discord {}.{}",
      "{} Open User Settings -> Sunbird -> Updater." =>
         "{} Откройте «Настройки пользователя → Настройки Sunbird → Обновления».",
      "Sunbird switches to {} when Discord restarts" =>
         "После перезапуска Discord Sunbird перейдёт на канал {}",
      "The launcher brings the {} loader." => "Лаунчер скачает загрузчик канала {}.",
      "Couldn't restart without plugins: {}" => "Не удалось перезапустить без плагинов: {}",

      // Mobile settings
      "Back" => "Назад",
      "Console" => "Консоль",
      "Debug" => "Отладка",
      "Discord" => "Discord",
      "Discord update" => "Обновление Discord",
      "Enabled" => "Включено",
      "File" => "Файл",
      "Info" => "Сведения",
      "Name" => "Название",
      "Author" => "Автор",
      "Permissions" => "Разрешения",
      "Gateway events" => "События шлюза",
      "Event rewrites" => "Изменение событий",
      "Gateway sends" => "Отправка через шлюз",
      "Discord API reads" => "Чтение через API Discord",
      "Discord API writes" => "Запись через API Discord",
      "Web requests" => "Веб-запросы",
      "Open links" => "Открытие ссылок",
      "Plugin database" => "База данных плагина",
      "Save files" => "Сохранение файлов",
      "Pick files" => "Выбор файлов",
      "Messages" => "Сообщения",
      "Global shortcuts" => "Глобальные сочетания клавиш",
      "Inter-plugin communication" => "Взаимодействие плагинов",
      "Hooks" => "Перехватчики",
      "Native code" => "Нативный код",
      "every event and the message cache" => "все события и кеш сообщений",
      "change or drop events" => "изменение или блокировка событий",
      "change or drop what Discord sends, like presence and voice" =>
         "изменение или блокировка исходящих данных Discord, включая статус и данные голосовой \
          связи",
      "read anything as you" => "чтение любых данных от вашего имени",
      "change anything as you" => "изменение любых данных от вашего имени",
      "any host" => "любой сервер",
      "any website or app" => "любой сайт или приложение",
      "read and write its own SQLite database" => "чтение и изменение своей базы данных SQLite",
      "save new files on your device" => "сохранение новых файлов на устройстве",
      "read files you choose on a phone" => "чтение файлов, которые вы выберете на телефоне",
      "read and rewrite" => "чтение и изменение",
      "keys pressed in any app" => "нажатия клавиш в любом приложении",
      "exchange data with other plugins" => "обмен данными с другими плагинами",
      "full access" => "полный доступ",
      "runs its own code, unchecked" => "выполнение собственного кода без проверки",
      "Plugin" => "Плагин",
      "Runtime" => "Среда выполнения",
      "Site" => "Сайт",
      "Status" => "Состояние",
      "Theme" => "Тема",
      "Version" => "Версия",
      "View" => "Посмотреть",
      "Update" => "Обновить",
      "Updates" => "Обновления",
      "Updating" => "Обновление",
      "Updating..." => "Обновление…",
      "Installed" => "Установлено",
      "Installing..." => "Установка…",
      "Uninstall" => "Удалить",
      "Install plugin" => "Установить плагин",
      "Edit code" => "Изменить код",
      "Save and restart" => "Сохранить и перезапустить",
      "Try again" => "Повторить",
      "Check for updates" => "Проверить обновления",
      "Ready to install" => "Готово к установке",
      "Open the installer" => "Открыть установщик",
      "Login kept" => "Повторный вход не нужен",
      "Discord is up to date" => "Установлена актуальная версия Discord",
      "Update failed" => "Ошибка обновления",
      "The update failed" => "Не удалось установить обновление",
      "Updating Discord" => "Обновление Discord",
      "Discord update available" => "Доступно обновление Discord",
      "Discord {}" => "Discord {}",
      "Get ready" => "Подготовка",
      "Native libraries" => "Нативные библиотеки",
      "Images for your screen" => "Изображения для вашего экрана",
      "Download Discord" => "Скачать Discord",
      "Download {}" => "Скачать {}",
      "Download the Sunbird loader" => "Скачать загрузчик Sunbird",
      "Patch and sign" => "Применить патч и подписать",
      "Download and install · {} MB" => "Скачать и установить · {} МБ",
      "Checked for Sunbird · {} MB" => "Проверено с Sunbird · {} МБ",
      "A newer Discord is ready" => "Доступна новая версия Discord",
      "A new loader, installed in-app" => "Новый загрузчик с установкой из приложения",
      "Android's installer has the update. Tap Update there, and Discord restarts on the new \
       version." =>
         "Обновление передано установщику Android. Нажмите в нём «Обновить», и Discord \
          перезапустится с новой версией.",
      "Keep Discord open, the installer opens when it is ready." =>
         "Не закрывайте Discord. Установщик откроется, когда всё будет готово.",
      "Tap Update above to install the prerelease loader." =>
         "Нажмите «Обновить» выше, чтобы установить предварительную версию загрузчика.",
      "Tap Update above to go back to the stable loader." =>
         "Нажмите «Обновить» выше, чтобы вернуться к стабильной версии загрузчика.",
      "Get Sunbird builds from the prerelease branch before they reach a release. They can break, \
       and switching back is one tap." =>
         "Получайте сборки Sunbird из ветки prerelease до официального выпуска. Возможны сбои. \
          Вернуться к стабильной версии можно одним нажатием.",
      "On prerelease builds. Turn this off, then tap Update to go back to Stable." =>
         "Вы используете предварительные сборки. Чтобы вернуться на Stable, отключите эту \
          настройку и нажмите «Обновить».",
      "Prerelease builds" => "Предварительные сборки",
      "Update channel" => "Канал обновлений",
      "What Sunbird checked" => "Что проверил Sunbird",
      "You have {}" => "У вас установлена версия {}",
      "Sunbird's patches and plugin hooks fit this build" =>
         "Патчи Sunbird и перехватчики плагинов совместимы с этой сборкой",
      "Discord's own signature on every file" => "На каждом файле есть подпись Discord",
      "Each download matches before it installs" =>
         "Перед установкой каждого файла проверяется его целостность",
      "Signed by Discord" => "Подписано Discord",
      "New loader, and {}" => "Новый загрузчик и {}",
      "Or get the full download from the site" => "Или скачайте полную версию с сайта",
      "To update, {}" => "Чтобы обновить приложение, {}",
      "No Sunbird loader is available for x86_64." => "Для x86_64 нет загрузчика Sunbird.",
      "Signed with another key, so this update cannot replace Discord." =>
         "Discord подписан другим ключом. Установить это обновление поверх него нельзя.",
      "Could not verify the APK's signer, so this update cannot replace Discord." =>
         "Не удалось проверить, кем подписан APK. Установить обновление поверх Discord нельзя.",
      "Choose a .js or .wasm file" => "Выберите файл .js или .wasm",
      "Choose a file?" => "Выбрать файл?",
      "Choose file" => "Выбрать файл",
      "{} can read the entire file you choose, including its name." =>
         "Плагин {} сможет прочитать весь выбранный файл и узнать его имя.",
      "Save to Downloads?" => "Сохранить в «Загрузки»?",
      "{} wants to save {} in Downloads. Other apps with access to this folder can read this copy." =>
         "Плагин {} хочет сохранить файл {} в «Загрузки». Другие приложения с доступом к этой \
          папке смогут прочитать копию файла.",
      "Language pack ({})" => "Языковой пакет ({})",

      // The loader's own update
      "Downloading plugins..." => "Загрузка плагинов…",
      "Downloading loader..." => "Скачиваем загрузчик…",
      "Downloading Sunbird update..." => "Загрузка обновления Sunbird…",
      "Signing the update..." => "Подписываем обновление…",
      "Opening Android's installer..." => "Открываем установщик Android…",
      "Self-update failed: {}" => "Не удалось обновить Sunbird: {}",
      "Signed with another key, {}" => "Подписано другим ключом, {}",
      "Could not verify the APK's signer, {}" => "Не удалось проверить, кем подписан APK; {}",
      "Download failed: {}" => "Ошибка загрузки: {}",
      "Downloaded loader is invalid" => "Загружен некорректный файл загрузчика",
      "Downloaded loader is invalid: {}" => "Загружен некорректный файл загрузчика: {}",
      "Split APK install, update from the site" =>
         "Приложение установлено из нескольких APK. Обновите его с сайта",
      "repatch Discord in the app that installed it" =>
         "повторно примените патч к Discord в приложении, через которое вы его установили",
      "patch a new IPA on sunbird.tools and install it over this one" =>
         "примените патч к новому IPA на sunbird.tools и установите его поверх текущей версии",
      "Discord did not redraw for this change, likely because its own theme is set instead of \
       following the system. New screens show it now, and all of Discord after a restart, which \
       leaving Sunbird's settings offers." =>
         "Discord не обновил экран. Возможно, в Discord выбрана своя тема, а не системная. \
          Изменения уже видны на новых экранах и появятся во всём приложении после перезапуска. \
          Sunbird предложит перезапуск при выходе из настроек.",

      // Mobile banners and toasts
      "Sunbird update available" => "Доступно обновление Sunbird",
      "Plugins updated" => "Плагины обновлены",
      "Updated plugins: {}, tap to update now" =>
         "Доступны обновления плагинов: {}. Нажмите, чтобы обновить",
      "Reloaded: {}" => "Перезагружено: {}",
      "Build {}, tap to update in-app" => "Сборка {}. Нажмите, чтобы обновить в приложении",
      "Build {}, patch a new IPA on the site" => "Сборка {}. Примените патч к новому IPA на сайте",
      "Build {}, {}" => "Сборка {}, {}",
      "Dismiss" => "Закрыть",
      "{}, checked for Sunbird. Tap to update" =>
         "Версия {} проверена с Sunbird. Нажмите, чтобы обновить",
      "Couldn't switch channels: {}" => "Не удалось сменить канал: {}",
      "this install cannot switch update channels in-app" =>
         "в этой версии нельзя менять канал обновлений из приложения",
      "The file picker failed: {}" => "Не удалось выбрать файл: {}",
      "Uninstall failed: {}" => "Ошибка удаления: {}",
      "Uninstalled {}" => "Удалено: {}",
      "Restored the bundled {}" => "Восстановлена встроенная версия {}",
      "Installed {}" => "Установлено: {}",
      "Installed {} over the bundled one" => "Плагин {} установлен поверх встроенной версии",
      "Updated {} {} → {}" => "Плагин {} обновлён: {} → {}",
      "Reinstalled {} {}" => "Плагин {} переустановлен, версия {}",
      "Updated {}" => "Обновлено: {}",
      "{}. It is on the Sunbird page now." => "{}. Теперь доступно на странице Sunbird.",
      "Imported {}" => "Импортировано: {}",
      "Updated {}, but not shown: {}" => "Обновлено, но не отображается: {}. Причина: {}",
      "Failed: {}" => "Ошибка: {}",

      // Mobile plugin pages
      "Reaches" => "Доступ",
      "its own settings and storage only" => "только собственные настройки и хранилище",
      "running" => "работает",
      "off" => "отключён",
      "failed" => "ошибка",
      "This plugin's code is not available" => "Код этого плагина недоступен",
      "This plugin is {} KB, too large to edit here" =>
         "Размер плагина {} КБ. Он слишком велик для этого редактора",
      "Loading the plugin list..." => "Загрузка списка плагинов…",
      "The plugin list did not load: {}" => "Не удалось загрузить список плагинов: {}",
      "No plugins found" => "Плагины не найдены",
      "Plugin updates" => "Обновления плагинов",
      "{} has an update" => "Доступно обновление для {}",
      "{} and {} have updates" => "Доступны обновления для {} и {}",
      "{}, {} and {} more have updates" => "Доступны обновления для {}, {} и ещё {}",
      "Plugin list" => "Список плагинов",
      "Copy your plugin list" => "Скопировать список плагинов",
      "Import a sunbird-plugins.json" => "Импортировать sunbird-plugins.json",
      "From a repository" => "Из репозитория",
      "owner/repo or an https:// index URL" => "владелец/репозиторий или https://-ссылка на индекс",
      "Sunbird does not review plugins from repositories. Add only those of people you trust." =>
         "Sunbird не проверяет плагины из репозиториев. Добавляйте только репозитории тех, кому \
          доверяете.",
      "Adding the repository..." => "Добавляем репозиторий…",
      "Added repository {}." => "Добавлен репозиторий {}.",
      "Removed repository {}." => "Удалён репозиторий {}.",
      "From Sunbird" => "От Sunbird",
      "Filter plugins" => "Фильтр плагинов",
      "Not Installed" => "Не установлены",
      "No enabled plugins" => "Нет включённых плагинов",
      "No disabled plugins" => "Нет отключённых плагинов",
      "Every listed plugin is installed" => "Все плагины из списка уже установлены",
      "From a URL" => "По ссылке",
      "From a file" => "Из файла",
      "Staff unlock" => "Настройки сотрудников Discord",
      "Grant the staff flag to unlock Discord experiments" =>
         "Включить флаг сотрудника, чтобы открыть эксперименты Discord",
      "Unlock Discord's staff settings and developer tools; relaunch Discord to apply" =>
         "Открыть настройки сотрудников Discord и инструменты разработчика. Для применения \
          перезапустите Discord",
      "Remote debug shell" => "Консоль удалённой отладки",
      "Listen on 127.0.0.1:4242 for ADB eval, logs & plugin hot-reload (adb forward tcp:4242 \
       tcp:4242)" =>
         "Слушать 127.0.0.1:4242 для выполнения кода через ADB, просмотра журнала и перезагрузки \
          плагинов на лету (adb forward tcp:4242 tcp:4242)",
      "Gateway hooks" => "Перехватчики шлюза",
      "Hook library" => "Библиотека перехвата",
      "vtable slot swap" => "замена записи в таблице виртуальных методов",
      "Sunbird {}" => "Sunbird {}",
      "{} (Unsupported)" => "{} (не поддерживается)",

      // Mobile themes
      "Install from a link" => "Установить по ссылке",
      "Import a theme" => "Импортировать тему",
      "Import an icon pack" => "Импортировать набор значков",
      "Repositories" => "Репозитории",
      "Import a file or ZIP" => "Импортировать файл или ZIP-архив",
      "Search themes and icon packs" => "Поиск тем и наборов значков",
      "Search plugins" => "Поиск плагинов",
      "registry pointer swap" => "подмена указателя в реестре",
      "Import an icon pack from a link or a file, or put one in the icon-packs folder." =>
         "Импортируйте набор значков по ссылке или из файла либо поместите его в папку icon-packs.",
      "Auto-update themes" => "Обновлять темы автоматически",
      "Check HTTPS links when Discord starts. Locally edited themes stay unchanged." =>
         "Проверять HTTPS-ссылки при запуске Discord. Темы с локальными правками сохранятся без изменений.",
      "{} is larger than {} bytes" => "Размер файла {} превышает {} байт",
      "Icon pack {} on" => "Набор значков {} включён",
      "Icon pack {} off" => "Набор значков {} отключён",
      "Icon pack {} is off" => "Набор значков {} уже отключён",
      "{} icons" => "Значков: {}",
      "Author: {}" => "Автор: {}",
      "Version: {}" => "Версия: {}",
      "Folder: icon-packs/{}" => "Папка: icon-packs/{}",
      "{} icon pack" => "Набор значков «{}»",
      "Delete icon pack {}?" => "Удалить набор значков «{}»?",
      "The pack is removed from the icon-packs folder. Import it again to get it back." =>
         "Набор будет удалён из папки icon-packs. Чтобы вернуть его, импортируйте набор заново.",
      "Icon pack" => "Набор значков",
      "Icons" => "Значки",
      "Folder" => "Папка",
      "Description" => "Описание",
      "Corner radius: {}%" => "Скругление углов: {}%",
      "Import a file" => "Импортировать файл",
      "Import from a link" => "Импортировать по ссылке",
      "No themes yet" => "Тем пока нет",
      "Theming is off" => "Темы отключены",
      "Colors set" => "Цвета применены",
      "Restart to finish" => "Для завершения перезапустите приложение",
      "Discord's own colors" => "Стандартные цвета Discord",
      "{} dark, {} light of {}" => "Для тёмной темы: {}, для светлой: {}, всего: {}",
      "light theme" => "светлой темы",
      "dark themes" => "тёмных тем",
      "This theme has no colors for Discord's {}, so Discord shows its own." =>
         "В этой теме нет цветов для {} Discord, поэтому используются стандартные цвета.",
      "{}. Discord keeps its own colors, and everything else works as before." =>
         "{}. Discord сохраняет стандартные цвета, остальные функции работают как прежде.",

      // The progress steps
      "done" => "готово",
      "working…" => "выполняется…",
      "{} s left" => "осталось {} с",
      "{} min left" => "осталось {} мин",
      "{} of {}" => "{} из {}",

      // Mobile runtime console
      "Evaluate JavaScript" => "Выполнить JavaScript",
      "Log, newest first" => "Журнал, сначала новые записи",
      "Nothing logged yet" => "В журнале пока нет записей",
      _ => return None,
   })
}

#[cfg(test)]
mod tests {
   use crate::{
      i18n::translate,
      language::Language,
   };

   #[test]
   fn first_launch_uses_discords_russian_locale() {
      let ru = Language::from_locale("ru-RU");
      assert_eq!(translate(ru, "Welcome to Sunbird"), "Добро пожаловать в Sunbird!");
      assert_eq!(translate(ru, "Start Sunbird on login"), "Запускать Sunbird при входе в систему");
      assert_eq!(translate(ru, "Auto-update Sunbird on launch"), "Обновлять Sunbird при запуске");
      let hint = translate(
         ru,
         "Sunbird is running inside Discord. Choose how it starts; you can change this \
          any time in User Settings -> Sunbird -> General.",
      );
      assert!(hint.contains("Настройки пользователя → Настройки Sunbird → Основные"));
   }
}
