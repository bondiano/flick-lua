# Переносимый MVU UI (`packages/ui`) и фреймовый хост World of Warcraft (`Wow.Ui`)

[English section in `lua-profiles.md`](../backends/lua-profiles.md#portable-mvu-ui-packagesui-and-world-of-warcraft-frame-host-wowui-18) · См. также: [`docs/ru/lua-ffi.md`](lua-ffi.md) · [`docs/backends/lua-profiles.md`](../backends/lua-profiles.md)

Пакеты [`packages/ui/`](../../packages/ui/) (`portable-ui` `0.1.0`) и [`packages/wow/`](../../packages/wow/) (`wow` `0.1.0`) реализуют детерминированную архитектуру Model-View-Update (MVU) поверх виджетов World of Warcraft (`Frame`, `FontString`, `Button`, `EditBox`, `ScrollFrame`, `Texture`) с повторным использованием фреймов из пула, коалесценцией перестроения якорей на границе кадра и проверкой на безголовом симуляторе [`bondiano/wow-ui-sim`](https://github.com/bondiano/wow-ui-sim) для профилей `lua/wow-retail` (`120105`) и `lua/wow-forever` (`16001`).

---

## Состав пакетов и модулей

| Модуль | Пакет и платформа | Назначение |
| - | - | - |
| `Mvu` | `packages/ui` (любая) | Компоненты `Component props model msg`, переходы `Next`, команды `Cmd` с политиками конкурентности (`Exhaust`, `Latest`, `Queue`, `Concurrent`), `Root`, конструкторы переносимых элементов (`stack`, `row`, `text`, `styled_text`, `button`, `input`, `scroll`, `image`, `list`, `empty`). |
| `Mvu.Style` | `packages/ui` (любая) | Переносимые токены раскладки и оформления: `Direction`, `Space`, `Size`, `Align`, `FontToken`, `ColorToken`, `LayoutProps`, `TextStyle`. |
| `Mvu.Store` | `packages/ui` (любая) | Разделяемое хранилище `Store state action` (`create`, `create_scoped`, `read`, `send`, `subscribe`, `close`) с синхронной рассылкой снимков без дубликатов. |
| `Mvu.Sub` | `packages/ui` (любая) | Ключевые подписки `Sub msg` и менеджер `SubManager`, сверяющий добавленные, сохранённые и удалённые ключи после каждого `update`. |
| `Mvu.Reconcile` | `packages/ui` (любая) | Реконсилер дерева с обновлением только изменившихся текстовых и атрибутных слотов и сопоставлением ключевых строк `list` справа налево. |
| `Mvu.Host` / `Mvu.TestHost` | `packages/ui` (любая) | Абстрактный контракт рендерера `Host h` и эталонный in-memory хост `TestHost` для модульных проверок без UI-движка. |
| `Mvu.Web` | `packages/ui` (`@when "js"`) | Веб-конструкции (`div`, `span`, `element`, `raw_html`, `stylesheet`, `attr`, `class_name`). На профилях `lua/wow-retail` и `lua/wow-forever` отвергаются на этапе `flick check` с кодом `FLICK-P064` и точной позицией `файл:строка:столбец`. |
| `Wow.Widgets` | `packages/wow` (`wow-retail \|\| wow-forever`) | Номинальные FFI-дескрипторы `Button`, `EditBox`, `ScrollFrame`, `Texture` (`flick.lua-ffi@^0.1.0`), относительные якоря `SetPoint`, шрифты, цвета и управление скриптами `OnClick` / `OnTextChanged` / `OnEnterPressed` / `OnVerticalScroll`. |
| `Wow.UiHost` | `packages/wow` (`wow-retail \|\| wow-forever`) | Реализация `Mvu.Host.Host WowNode` с ограниченными пулами `Wow.Pool.FramePool`, коалесценцией `commit` через `Wow.Batch.FrameScheduler` + `DirtyFlag` и фильтрацией повторных записей текста через `Wow.Batch.write_text_if_changed`. |
| `Wow.Ui` | `packages/wow` (`wow-retail \|\| wow-forever`) | Фасад аддона: `mount_app`, `mount_app_scoped`, `close_app`, подписки на события и таймеры WoW (`on_event`, `on_coalesced_event`, `on_unit_event`, `every`, `after`) и готовая панель статуса `StatusPanel`. |

---

## Отображение переносимых элементов в виджеты World of Warcraft

| Элемент `Mvu` | Виджет WoW | Поведение при обновлении и размонтировании |
| - | - | - |
| `Mvu.stack layout children` | `Frame` (`DirectionColumn`) | Дочерние фреймы выстраиваются сверху вниз через `SetPoint("TOPLEFT", prev, "BOTTOMLEFT", 0, -gap)` с учётом `padding` и `align`. |
| `Mvu.row layout children` | `Frame` (`DirectionRow`) | Дочерние фреймы выстраиваются слева направо через `SetPoint("TOPLEFT", prev, "TOPRIGHT", gap, 0)` с учётом `padding` и `align`. |
| `Mvu.text` / `Mvu.styled_text` | Контейнер `Frame` + `FontString` | Текст записывается через `Wow.Batch.write_text_if_changed`, пропуская неизменившиеся строки (`SetText` вызывается ровно для изменившихся слотов). |
| `Mvu.button` / `Mvu.button_text` | `Button` | Управляет `SetText`, `SetEnabled`, `SetNormalFontObject` и скриптом `OnClick`; замыкание обработчика обновляется на месте без повторной перепривязки `SetScript`. |
| `Mvu.input` | `EditBox` (`SetAutoFocus(false)`) | Передаёт пользовательский ввод только при `userInput == true` в `OnTextChanged` (программный `SetText` не зацикливает `update`) и обрабатывает `OnEnterPressed`. |
| `Mvu.scroll` | `ScrollFrame` + дочерний `Frame` | Привязывает прокручиваемый контейнер через `SetScrollChild`, синхронизирует `SetVerticalScroll` и пробрасывает `OnVerticalScroll`. |
| `Mvu.image` | Контейнер `Frame` + `Texture` (`ARTWORK`) | Растягивает текстуру по краям родительского фрейма и обновляет путь `SetTexture` только при изменении. |
| `Mvu.list layout keyed_rows` | Контейнер `Frame` + пул строковых `Frame` | Сопоставляет строки по строковому ключу (`KeyedRow.key`): при перестановке переиспользует те же экземпляры `Frame`, а при удалении скрывает фрейм, очищает якоря и возвращает его в `row_pool`. |

---

## Токены раскладки, шрифтов и цветов

| Токен `Mvu.Style` | Отображение в WoW API |
| - | - |
| `SpaceNone`, `SpaceXs`, `SpaceSm`, `SpaceMd`, `SpaceLg`, `SpaceXl` | `0`, `4`, `8`, `12`, `16`, `24` пикселей отступа (`padding`) или промежутка (`gap`) в `SetPoint` |
| `SizeAuto`, `SizePx w`, `SizeFill` | Автоматический размер по содержимому / строке, явный `SetWidth(w)` / `SetHeight(h)` или заполнение доступной ширины родителя за вычетом `2 * padding` |
| `AlignStart`, `AlignCenter`, `AlignEnd`, `AlignStretch` | Якоря `TOPLEFT`, `TOP` / `LEFT`, `TOPRIGHT` / `BOTTOMLEFT` и растяжение поперечной оси |
| `FontBody`, `FontSmall`, `FontHeader`, `FontLarge`, `FontHighlight` | Объекты шрифтов `GameFontNormal`, `GameFontNormalSmall`, `GameFontNormalLarge`, `GameFontNormalHuge`, `GameFontHighlight` (`ChatFontNormal` по умолчанию для `EditBox`) |
| `ColorDefault`, `ColorMuted`, `ColorAccent`, `ColorDanger`, `ColorSuccess`, `ColorRgba` | `SetTextColor(r, g, b, a)` на `FontString` (золотой стандарт WoW, приглушённый серый, голубой акцент, красный, зелёный или явный RGBA) |

---

## Жизненный цикл фреймов, пулы и коалесценция кадров

Во фреймовом движке World of Warcraft созданные виджеты нельзя уничтожить сборщиком мусора. `Wow.UiHost` соблюдает три строгих инварианта:

1. **Повторное использование через `Wow.Pool.FramePool`:** для каждого класса виджетов (`containers`, `rows`, `texts`, `buttons`, `inputs`, `scrolls`, `images`) создаётся ограниченный по ёмкости пул (`pool_capacity`). При удалении строки из `Mvu.list` её `Frame` немедленно получает `Hide()`, `ClearAllPoints()`, `SetParent(nil)` и возвращается в `row_pool`; следующая вставка строки забирает этот же `Frame` из пула без вызова `CreateFrame`.
2. **Нулевое число висячих обработчиков после закрытия (`Wow.Ui.close_app` / выход из `Scope`):** размонтирование дерева рекурсивно очищает `OnClick`, `OnTextChanged`, `OnEnterPressed`, `OnVerticalScroll` и `OnUpdate` (`FrameScheduler.dispose`), отписывает все `Mvu.Sub` (`Wow.Events` и `Wow.Timer`), скрывает корневой фрейм и возвращает все дочерние виджеты в пулы (`active_script_count == 0`).
3. **Коалесценция `commit` на границе кадра:** пачка обновлений внутри одного кадра взводит `Wow.Batch.DirtyFlag` и планирует ровно один проход перестроения якорей в `Wow.Batch.FrameScheduler` (`OnUpdate` отключается сразу после сброса флага, поэтому в простое расход `OnUpdate` равен нулю).

---

## Отказ компиляции для `Mvu.Web` на профилях WoW

Модуль `Mvu.Web` помечен атрибутом `@when "js"`. Любое обращение к `Mvu.Web.div`, `Mvu.Web.raw_html` и другим веб-элементам при сборке под `lua/wow-retail` или `lua/wow-forever` завершается ошибкой `flick check` (`FLICK-P064`) в точной позиции вызова в исходном файле `.fl` (проверяется в `examples/wow-status-addon/verify.mjs`).

---

## Безголовая проверка в `bondiano/wow-ui-sim`

Репозиторий фиксирует ревизию [`bondiano/wow-ui-sim`](https://github.com/bondiano/wow-ui-sim) в [`tools/wow-sim/lib.mjs`](../../tools/wow-sim/lib.mjs) и собирает два изолированных безголовых бинарника `wow-sim` (`client-retail` для `120105` и `client-wowforever` для `16001`) вместе с кэшами Blizzard UI и таблиц DB2:

```bash
nix develop
just setup-wow-sim                     # сборка wow-sim и синхронизация кэшей Retail + Forever
WOW_SIM_REQUIRED=1 just lua-probes     # запуск проб FlickProbes в Lua 5.1, LuaJIT, LÖVE и wow-ui-sim
WOW_SIM_REQUIRED=1 just lua-wow        # сборка FlickStatus, luac -p, wow_sim.lua и wow-ui-sim (run-tests + dump-tree)
```

Что проверяет `just lua-wow` ([`examples/wow-status-addon/verify.mjs`](../../examples/wow-status-addon/verify.mjs)):

- аудит `packages/wow/api-snapshot.json` против `wow-retail.txt` и `wow-forever.txt`;
- полную сборку `examples/wow-status-addon` для `lua/wow-retail` и `lua/wow-forever` и проверку всех чанков через `luac -p`;
- прогон песочницы PUC-Rio Lua 5.1.5 (`wow_sim.lua` и `wow_perf_sim.lua`), включая счётчик вызовов `CreateFrame` / `CreateFontString` / `SetText` (обновление ровно 1 текстового слота по клику), `rawequal`-идентичность переиспользуемых фреймов строк при перестановке и удалении/вставке, коалесценцию `commit` и отсутствие привязанных скриптов после закрытия;
- реальный прогон `wow-sim run-tests FlickStatus` (`4/4` тестов, включая асинхронный тик `OnUpdate` через `C_Timer.After`) и проверку дерева фреймов `wow-sim dump-tree --filter Flick` (`FlickCounterRoot`, `FlickRosterRoot`) на обоих профилях;
- негативные проверки `flick check`, включая отказ `Mvu.Web.div` и `Mvu.Web.raw_html` с точной локацией `src/Bad.fl:<line>:<col>`.

> [!NOTE]
> `wow-ui-sim` исполняет реальный код Blizzard UI и сгенерированные аддоны поверх интерпретатора `rilua` и смоделированного фреймового движка, но не заменяет закрытый бинарный клиент Blizzard C++ для окончательной валидации боевого taint-стека FrameScript.
