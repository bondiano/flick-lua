# Справочник по ABI значений `flick.lua-ffi@0.1.0`, наблюдениям хоста и командам `lua:ffi`

[English version](../lua-ffi.md) · См. также: [`docs/custom-hosts.md`](../custom-hosts.md) · [`docs/backends/lua-profiles.md`](../backends/lua-profiles.md)

Публикуется WebAssembly-компонентом бэкенда `flick/lua` (`flick.lua-ffi@0.1.0`):

**ABI:** `flick.lua-ffi@0.1.0` · **Непрозрачный тип по умолчанию:** `any` · **Тип перехвата `catch`:** `any` (языковой элемент `string`)

| Ключ | Flick | Хост Lua | Преобразование | Направление | Примечания |
| - | - | - | - | - | - |
| `unit` | `Unit` | `nil / отбрасывается` | `none` | `both` | При `arity 0` аргументы в Lua не передаются; результат `Unit` отбрасывает возвращаемые значения хоста и даёт `()` во Flick (представлен как `true`, никогда не `nil`) |
| `bool` | `Bool` | `boolean` | `none` | `both` | Строгий `boolean` Lua (`true` или `false`) без приведения по истинности |
| `int` | `Int` | `number` | `none` | `both` | Число IEEE 754 binary64 `number`, приводимое на входе к знаковому 32-битному целому (`Int32`) |
| `int8`, `int16`, `uint8`, `uint16`, `uint32` | `Int8`…`UInt32` | `number` | `none` | `both` | Маскирование или знаковое расширение `number` до точной разрядности на границе FFI |
| `float` | `Float` | `number` | `none` | `both` | Число двойной точности IEEE 754 binary64 `number` |
| `float32` | `Float32` | `number` | `none` | `both` | Округление `number` до IEEE 754 binary32 на входе |
| `string` | `String` | `string` | `copy` | `both` | Байтовая строка Lua; некорректные последовательности UTF-8 нормализуются в WTF-8 (`U+FFFD`) |
| `bytes` | `Bytes` | `string` | `none` | `both` | Неизменяемая сырая байтовая строка Lua с сохранением встроенных байтов `NUL` |
| `never` | `Never` | `never` | `none` | `both` | Необитаемый пустой тип |
| `option` | `Option a` | `nil \| T` (на границе) или nil-безопасная таблица | `copy` | `both` | Внутри представлен тегированным вариантом без коллизий (`None`, `Some None`, `Some false`, `Some ()` различимы); `nullable` переводит `nil` в `None` (сохраняя `false`), а `optional i` передаёт `None` как `nil` |
| `result` | `Result e a` | `(V…, E)` или `(boolean, V \| E)` | `copy` | `both` | `returns nil_err` отображает пару `(val…, err)` (например, `love.filesystem.read`), а `returns ok_err` — `(ok, val_or_err)` в `Result e a` |
| `tuple` | `(a, b, …)` | множественный возврат `(r1, r2, …)` или плотная таблица | `copy` | `both` | Захват через `select('#', ...)` сохраняет арность, промежуточные и хвостовые `nil` и `false` без «дыр» в таблицах |
| `list` | `List a` | `{ T, … }` | `copy` | `both` | Копия плотной 1-индексированной последовательности Lua; мутации на стороне хоста не затрагивают `List`; `variadic` разворачивает список в хвостовые аргументы вызова |
| `func_ref` | `FuncRef (a -> b)` | `function(a, …) -> b` | `none` | `both` | Функция Flick без захватов, адаптированная к арности Lua с сохранением идентичности ссылки |
| `function` | `a -> b` | `function(a, …) -> b` | `none` | `both` | Замыкание или частичное применение Flick, адаптированное к арности хоста со слабым кэшированием обёртки (`K.wrap_cb`) |

Непрозрачные номинальные типы (`type Handle`) пересекают границу FFI по ссылке, сохраняя таблицы Lua, `userdata` и метатаблицы. Структурные записи, пользовательские ADT, `BigInt`, `Int64`, `UInt64`, `JsValue` и `Unknown` на обычных границах `foreign` отклоняются (`FLICK-F013` / `P012`); для сериализации используйте явные кодеки, а для объектов хоста — номинальные дескрипторы. Экспортируемые функции `@export "name"` публикуются в `ns.exports.<name>` через `_flick/exports.lua`.

## Адаптеры `foreign`-объявлений

| Адаптер | Влияние на кодогенерацию Lua и статические проверки |
| - | - |
| `method` / `this` | Передаёт аргумент `0` как получателя вызова через двоеточие (`recv:method(a1, …)`). Требует `arity >= 1` и простого идентификатора метода в `from global "<method>"`. |
| `optional i` | Передаёт `None` как `nil` в параметре с 0-индексом `i`, сохраняя позиционные `nil`-слоты. |
| `nullable` | Преобразует возвращаемый `nil` в `None`, а любое непустое значение (включая `false`) — в `Some v` для типа `Option a`. |
| `variadic` | Разворачивает последний параметр `List a` в хвостовые аргументы Lua (`unpack`). |
| `returns multi` | Захватывает несколько возвращаемых значений Lua `(r1, r2, …)` в кортеж фиксированной длины через `select('#', ...)`. |
| `returns nil_err` | Отображает конвенцию Lua `(val…, err)` (`val == nil` -> `Err err`, иначе `Ok val`) в `Result e a`. |
| `returns ok_err` | Отображает конвенцию Lua `(ok, val_or_err)` (`ok == true` -> `Ok val`, `ok == false` -> `Err err`) в `Result e a`. |
| `yields` | Помечает `{Async}`-вызов хоста, способный приостанавливать текущую корутину Lua (`ngx.sleep`, `task.wait`); отклоняется на профилях без приостановки (`lua/wow-*`, `FLICK-P012`). |
| `retention call \| owner \| forever` | Задаёт время жизни обратного вызова: только на время вызова (`call`), во владении объекта/соединения (`owner`) или до завершения процесса (`forever`). |

## Наблюдаемая семантика хоста, контексты безопасности WoW и секретные значения

По умолчанию `flick/lua` считает каждое обращение к глобальному имени динамическим (`lookup dynamic`), доступ к таблицам и `userdata` — наблюдаемым через метаметоды (`metamethod observable`), а каждый обратный вызов — реентерабельным (`reentrancy reentrant`). И отладочная, и релизная сборка сохраняют чтение глобальных таблиц в точке вызова и точное число срабатываний `__index`/`__eq`. Захват локального псевдонима на уровне чанка разрешён только при явной аннотации `lookup snapshot` или `lookup stable` и запрещён для методов, `caller sensitive`, боевых проверок `combat` и явного `metamethod observable`.

- **Чувствительность к вызывающему контексту и барьеры `pcall`:** `caller sensitive` сохраняет контекст стека и понижает `catch` напрямую в `pcall(callee, args…)` без промежуточных замыканий и встраивания. `caller intrinsic` допускает только насыщенные прямые вызовы. `caller restricted_snippet` и `@lua "restricted_snippet"` отклоняются с `FLICK-P012`: обычный код Flick не может выдаваться за защищённый сниппет Blizzard.
- **Боевая блокировка (`combat`):** `combat runtime_check` и `combat protected` запрещают вынос за циклы и межоператорное встраивание. `combat static_capability` и `@lua "combat_capability"` отклоняются с `FLICK-P012`.
- **Секретные значения Midnight (`@lua "secret"`):** Непрозрачные типы с атрибутом `@lua "secret"` и адаптерами `secret_result`, `secret_sink`, `secret_arg i` передаются в одобренные приёмники без вставок сравнения, арифметики, хэширования, форматирования или сериализации. Любая недопустимая универсальная операция (`==`, `<`, `show`, `hash`, ключи `HashMap`, `Codec`/`Json`/`Fln`) отвергается на этапе компиляции с `FLICK-P012`.
- **Происхождение (`provenance`) и принцип fail-closed:** `provenance "<profile>@<version> [sha256:…]"` (а также привязанный к профилю `reviewed`) сверяется с активным профилем и версией хоста; расхождения и неизвестные обязательные наблюдения `requires "<observation>"` отклоняются с `FLICK-P012`.

---

## Импорт статических определений API Lua и Luau (`lua:ffi import`)

Компонент `flick/lua` предоставляет две встроенные команды:

```bash
flick lua:ffi import <source> --out <dir> [опции]
flick lua:ffi check [пути...] [--source <файл>...] [--policy <policy.toml>]
```

### Гарантия статического разбора без выполнения кода

`lua:ffi import` и `lua:ffi check` разбирают входные файлы исключительно как статические декларации внутри изолированного WebAssembly-компонента. Команды никогда не запускают `lua`, `luajit`, `luau`, `loadstring`, `dofile` или `require` на входных определениях. Любой файл, содержащий исполняемые инструкции, непустые тела функций, циклы, вызовы `require(...)`, shebang-заголовки или поля `"script"`/`"eval"`, немедленно отвергается с диагностикой `FLICK-F008`.

### Поддерживаемые форматы входных определений

| Формат (`--kind`) | Расширения / автоопределение | Извлекаемые статические конструкции |
| - | - | - |
| `luau` | `.d.luau`, `.luau` | Псевдонимы `type` / `export type`, `declare function`, пространства имён `declare <ns>: { … }`, классы `declare class … end` (методы с `self`/`:`, статические функции, сигналы `RBXScriptSignal<…>`), обобщённые параметры `<T>`, теги `-- @yields`, `-- @pure`, `-- @retention`, `-- @returns`, `-- @security` |
| `luals` | `.d.lua`, `.lua` | Аннотации `---@meta`, `---@version`, `---@class`, `---@alias` (включая объединения строковых литералов `---\|`), `---@generic`, `---@param`, `---@return`, `---@overload`, `---@async`, `---@returns`, `---@retention` и пустые заголовки-заглушки `function M.f(...) end` / `function M:m(...) end` / `local M = {}` / `return M` (библиотеки `OpenResty` `ngx.*`, `resty.redis` и др.) |
| `roblox-dump` | `.json` (`Classes` + `Version`) | Дамп API движка Roblox: `Classes` (`Function`, `Event`, `Callback`, `Security`, теги `Yields` / `CanYield` / `CustomLuaState`) и перечисления `Enums` |
| `love` | `.json` или `.toml` | Проверенные описания привязок LÖVE с обязательной фиксацией `flavor` (`love-11.5`), `version`, `build`, `input_revision`, региональных дескрипторов (`region_scoped`, например `Contact (s : Region)`), конвенций возврата `return_convention` и политики удержания обратных вызовов `retention` |
| `wow-snapshot` | `api-snapshot.json` (`profiles`) | Зафиксированные снимки API World of Warcraft (`--flavor wow-retail` или `--flavor wow-forever`) с обязательными полями `version`, `build`, `input_revision`/`source_mirror`, `security`, `may_return_secret`, `protected_in_combat`, `retention` и списком запрещённых сниппетов `restricted_snippet_policy` |

### Правила отображения типов, методов, событий и эффектов

| Конструкция Lua / Luau | Генерируемое объявление Flick |
| - | - |
| Класс или `userdata` (`declare class Instance`, `---@class RedisClient`) | Необитаемый номинальный дескриптор `type Instance` (`@lua "secret"` для секретных значений; `type Contact (s : Region)` при `region_scoped = true`) |
| Метод через двоеточие (`Class:method(a, b)`) | `Class -> A -> B ->{} R` с `from global "method"` и адаптером `method` |
| Необязательный параметр (`x?: T` / `T \| nil`) | Параметр `Option T` с адаптером `optional i` |
| Возврат `T?` / `T \| nil` | Результат `Option T` с адаптером `nullable` |
| Множественный возврат `(A, B, C?)` | Кортеж `(A, B, Option C)` с `returns multi` (сохраняет арность и хвостовые `nil` через `select('#', ...)`) |
| Коррелированный возврат `(val…, err)` / `(ok, val_or_err)` | `Result Err Ok` с `returns nil_err` или `returns ok_err` |
| Событие (`RBXScriptSignal<(A)>`, `Event`, `kind = "event"`) | Региональная подписка `Recv -> (A ->{} Unit) ->{Scope s} EventConnection` с автоматическим отключением через `Scope.defer` и `retention owner` |
| Приостанавливаемая функция (`@async`, `@yields`, `Yields`, `may_yield`) | Эффект `->{Async} R` с адаптером `yields` |
| Закрытый уровень доступа / защищённый сниппет (`PluginSecurity`, `RobloxScriptSecurity`, `restricted_snippet`) | `foreign blocked <name> "unsupported: …"` со статусом `blocked` в `ffi-lock.json` |

### Генерация пакетов окружения хоста (`--host-package`)

Флаг `--host-package <host>` создаёт самодостаточный библиотечный `[host]`-пакет в каталоге `--out`:

```bash
flick lua:ffi import defs/roblox.d.luau --out hosts/roblox --host-package roblox
flick lua:ffi import defs/openresty.d.lua --out hosts/openresty --host-package openresty
```

Создаваемые файлы:

- `flick.toml` — секции `[package]` (`when = "lua && roblox"` или `"lua && luajit && openresty"`), `[package.abi]` (`"flick.lua-ffi" = "^0.1.0"`) и `[host]` (`name`, `backend = "flick/lua"`, требование к диалекту `requires = "lua51"` или `"luajit"` и теги окружения `tags`).
- `src/Host/<Pkg>/Generated.fl` — модуль привязок с защитой `@when`, комментариями происхождения и SHA-256 отпечатками символов.
- `ffi-lock.json` — детерминированный lock-файл с фиксацией `source_sha256`, `policy_sha256`, `provenance`, `flavor`, `version`, `build`, `input_revision` и поэкспортных статусов (`verified`, `imported`, `blocked`).

### Файл политики (`policy.toml`)

Файл `policy.toml` в целевом каталоге (или по пути `--policy`) позволяет уточнять конвенции возврата, имена конструкторов перечислений и наблюдения хоста без ручного редактирования `Generated.fl`:

```toml
strict = false
reviewed = false
require_observations = false

[enums.HttpMethod]
"GET" = "Get"
"POST" = "Post"

[exports."RedisClient:get"]
returns = "nil_err"
mode = "async"

[exports."ngx.timer.at"]
retention = "owner"
```

---

## Проверка сгенерированных и проверенных привязок (`lua:ffi check`)

Команда `flick lua:ffi check` сверяет FFI-модули с исходными определениями API в режиме только для чтения, не перезаписывая файлы на диске:

```bash
flick lua:ffi check
flick lua:ffi check hosts/roblox hosts/openresty
flick lua:ffi check src/Wow --source packages/wow/api-snapshot.json
```

Диагностические коды `lua:ffi check`:

- **`FLICK-F006` (рассинхронизация сгенерированных файлов):** `Generated.fl` или `ffi-lock.json` отличается от актуального результата `lua:ffi import` для текущих определений и `policy.toml`.
- **`FLICK-F007` (устаревшая ручная привязка `reviewed` или пропуск обязательных метаданных):** объявление `foreign` с меткой `reviewed "<provenance> sha256:…"` ссылается на удалённый или изменившийся символ либо опускает обязательные адаптеры (`method`, `retention`, `nullable`, `returns`, `yields`, `combat`, `caller`, `secret_*`).
- **`FLICK-F008` (ошибка источника или политики):** отсутствует исходный файл определений, `policy.toml` ссылается на несуществующий символ, пропущены обязательные поля метаданных LÖVE/WoW или входной файл требует выполнения кода Lua/Luau.
