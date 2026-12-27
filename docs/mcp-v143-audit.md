# Отчёт по оптимизации плагина Stainless REAPER MCP

Дата: 2026-12-27
Автор проверки: Kimi Work agent (сессия мастеринга `boom-novi-god`, реальная работа через MCP API несколько часов, ~100+ вызовов и десятки полных/сегментных рендеров).

---

## 0. Область проверки и важное расхождение версий

Проверялись три источника, и они **не совпадают между собой**:

| Артефакт | Путь / версия | Роль в наблюдениях |
|---|---|---|
| Реально вызываемый MCP-сервер (stdio) | `C:\Users\stan\AppData\Local\Programs\stainless-reaper-mcp\stainless-reaper-mcp.exe` (от 26.12.2026, схемы через `reaper_tool_describe` соответствуют плагину Kimi **v1.4.3**) | Главный источник поведения. Все «живые» repro ниже сделаны против него. |
| Живой Lua-мост установленной версии | `C:\Users\stan\AppData\Local\Programs\stainless-reaper-mcp\bridge\stainless_reaper_mcp_bridge.lua` (22 336 строк) и его копия `C:\Users\stan\AppData\Roaming\REAPER\Scripts\stainless_reaper_mcp_bridge.lua` (26.12, 15:52) | Ниже ссылки на строки вида **«Lua v1.4.3: L…»** даны по этому файлу. |
| Локальный рабочий репозиторий | `D:\soft-projects\stainless-reaper-mcp` — `git HEAD = 57a04be` («Update MCP Registry server.json to v1.2.0», `Cargo.toml` `1.2.1-dev`) + **незакоммиченные правки от 27.12** (`README.md`, `bridge/...lua`, `src/analysis_tools.rs`, `src/guide.rs`, `src/host.rs`, `src/logging.rs`, `src/server.rs`, `tests/lua_bridge.rs`) | Ссылки на него даны явно как **«repo worktree»** с указанием файла/строк. |

### Проблема 0: рассинхрон поставляемой сборки, репозитория и встроенного гайда

- В бинарнике v1.4.3:
  - `track_freeze` принимает только `track_index`, описание ровно одно предложение (`"Freeze a track to stereo audio using REAPER action 41223."`). Инструментов `track_freeze_batch` и `track_unfreeze_batch` в нём **нет** (`reaper_tool_describe` не вернул `track_freeze_batch`).
  - В Lua v1.4.3 `handlers["track.freeze"]` — 7 строк (Lua v1.4.3: L3077–3084), без `allow_disk_write`, без pre-check пустых дорожек, без проверки readback.
  - При этом уже присутствуют `track_read`, `track_write`, `reaper_guide`, `fx_tune_param`, `measure_compare_to_reference` и др.
- В рабочей копии репозитория (`src/server.rs` L5930–5968, `src/guide.rs` L248–249) описания уже обещают другое: `track_freeze` с `allow_disk_write`, precheck пустых айтемов, восстановлением выделения и верификацией состояния, плюс `track_freeze_batch`.

**Риск для агента:** `reaper_guide()` отдаёт агенту текст, обещающий защиты, которых в реально подключённом бинарнике нет. Агент полагается на гайд и попадает в модальный диалог/стек фризов. Даже для человека разработчика правки в `D:\soft-projects` могут не попадать в сборку, которую использует клиент.

**Что сделать:**
1. Встраивать `server_version` и `git_commit` в сервер (`Cargo.toml` / build script) и отдавать их в `bridge.ping` / `bridge_get_status`. Мост (Lua/EEL2) при загрузке тоже сообщает свою `bridge_version`/`build_hash`; при старте сервер сверяет хеш ожидаемого Lua-моста с загруженным и явно предупреждает (`bridge_version_mismatch: true`) при расхождении, а не падает потом на неизвестных полях.
2. Проверить, откуда собирается артефакт v1.4.3 в `AppData\Local\Programs\...` и почему он расходится с `D:\soft-projects` (ветки/другой репозиторий маркетплейса Kimi). Унифицировать CI-релиз: один коммит → EXE + Lua-мост + `reaper_guide` из одного и того же дерева.
3. Утверждения в `guide.rs` о гарантиях инструментов подкреплять автотестами на реальный handler моста (см. тесты приёмки ниже), а не писать вручную отдельно от Lua.

---

## 1. Сводная таблица приоритетов

| ID | Приоритет | Проблема / улучшение | Эффект для агента и пользователя | Трудоёмкость |
|---|---|---|---|---|
| P0-1 | **P0 (баг)** | Round-trip `value` в `fx_get_params` ↔ `fx_set_param` портит параметр при `verified: true` | Исключает тихую порчу gain/порогов при «прочитал → вернул назад» | S (1–2 часа + тест) |
| P0-2 | **P0 (баг)** | `track_freeze` / `track_unfreeze`: стек `I_FREEZECOUNT` (1→2→3), ложная верификация, модальный диалог, потеря selection | Устраняет «залипшие» фризы, повторные рендеры фризов и зависшие вызовы | M (1–2 дня с async-контроллером) |
| P1-1 | **P1** | `fx_set_param` на выгруженных модулях плагина (Ozone `EQ`/`DYN`) проходит с `verified: true` без изменения звука | Защищает от десятков минут настройки «вхолостую»; даёт звуковую верификацию | S (доки + флаг) / M (`verify_audio`) |
| P1-2 | **P1 (баг аналитики)** | `measure_compare_to_reference`: сравнение разных окон LRA/LUFS с советом «check bus compression»; баг приоритета `seconds` над `mix_end_time` | Исключает ложную диагностику «микс пережат» и ошибки гейна лимитера | S–M (несколько часов) |
| P1-3 | **P1 (баг ответа)** | В `fx_set_param` `plan.success = true` выставляется безусловно даже при `verified = false` | Агент перестаёт считать неудачную запись успешной | S (10 строк Lua + тест) |
| P2-1 | **P2 (токены/скорость)** | `fx_get_params` не принимает список индексов/`offset` и выбрасывает `minval`/`maxval` | До 10–50x меньше JSON на readback в Ozone/Pro-Q; точные реальные значения | S–M |
| P2-2 | **P2 (эргономика)** | `reaper_guide` отдаёт ~56,7 КБ целиком без `topic`; критические ловушки не продублированы в `description` инструментов | Гайд начнут реально читать вместо обхода; экономия десятков тыс. токенов | S |
| P2-3 | **P2 (доки)** | `script_run`: недокументированные формат `return_value`, строковые ключи таблиц, отсутствие `json`, мульти-возврат Lua (`GetTrackName`) | Меньше бесполезных скриптов и неправильных парсеров | S |
| P2-4 | **P2 (надёжность VST)** | `fx_set_param` continuous/formatted делает одну запись без доводки при лаге плагина (`value=-6` → `-6,60 dB`) | Точная запись без ручного цикла retry со стороны агента | S–M |
| P2-5 | **P2 (аналитика)** | Разные полосы под одинаковыми именами (`low_mid` и т.д. в `perceptual_zones` и `stereo bands`); нет эхо-окна анализа; `skip_postprocessing` и `start_time` без описаний | Меньше ошибок сравнения и прозрачность того, что измерено | S |
| F-1 | **Feature** | `fx_tune_multi` — мультипараметрический замкнутый подбор под вектор целей (стерео-ширина по полосам / зоны спектра + ограничения TP/LRA) | Мастеринг под референс становится встроенной функцией, а не внешним Python-скриптом | M–L (2–4 дня на базе `fx_tune_param`) |

---

## 2. P0 — критические баги

### P0-1. Round-trip параметра портит значение, а `verified` остаётся `true`

**Где в коде (Lua v1.4.3):**
- `build_fx_params` (L711–759):
  - L732: `local value = reaper.TrackFX_GetParam(track, fx_index, i)` — второй и третий возвращаемые `minval, maxval` выбрасываются. Для VST/VST3 `TrackFX_GetParam` возвращает нормированное значение `0..1` (поэтому на Pro-L `value` совпал с `normalized_value`).
  - L746: `params[#params + 1] = { ..., value = value, normalized_value = norm_v, display = display }`.
- `fxkit.plan_fx_param` (L7575–7697):
  - L7625–7640: числовой `args.value` без `raw=true` и без `normalized=true` идёт в `fxkit.continuous_value` как значение **в единицах отображения**.
  - L7666: `plan.value = iface.param(p)` — в ответе поле `value` снова нормированное, замыкая порочный круг при повторной передаче.

**Живое воспроизведение (Pro-L 2, мастер, `fx_index = 1`, параметр `0` `Gain`):**
1. `fx_get_params` вернул:
   `{"display": "+8.70 dB", "index": 0, "name": "Gain", "normalized_value": 0.29, "value": 0.29}`.
2. Вызов `fx_set_param` с аргументами `{"track_index": -1, "fx_index": 1, "param": 0, "value": 0.29}` вернул в `data`:
   `{"display": "+0.29 dB", "display_after": "+0.29 dB", "display_before": "+8.70 dB", "exact": true, "success": true, "target_normalized": 0.0095, "value": 0.0095, "verified": true}`.
3. Итог: усиление лимитера упало с **+8,70 dB до +0,29 dB**, при этом `exact: true` и `verified: true` — агент считает, что параметр сохранён! (В тесте значение сразу вернули на `+8.70 dB` и проект сохранили.)

Проверка `exact` в L7669–7682 не ошибается сама по себе: она честно сравнила число в `display` с числом, поданным в `value` (`0.29`), просто семантика входного и выходного поля `value` противоположная.

**Как исправить:**
1. В `build_fx_params` (и `take_fx.get_params`, `fx.get_instrument` — там тоже `value = TrackFX_GetParam`, Lua v1.4.3 L6664–6667) заменить двусмысленный `value` на явные поля:
   - `normalized_value` — `TrackFX_GetParamNormalized`;
   - `raw_param_value` и `param_min`, `param_max` — все 3 возвращаемых `TrackFX_GetParam`;
   - оставить `value` только как deprecated alias с пометкой в описании или убрать в мажорной версии (безопаснее оставить alias на 1 релиз, но документировать, что это raw normalized).
2. В ответе `fx.set_param` не возвращать нормированное значение под именем `value` (L7666) — писать `normalized_value` / `raw_param_value`, а отдельно `input_value`.
3. Добавить эвристический warning (не ломающий API): если в `value` пришло число в `[0, 1]`, а текущий числовой `display` параметра лежит вне примерно `[-2, 2]` (например dB gain лимитера `+8.7`), включать в ответ `warning: "Numeric value is interpreted in display units (e.g. dB). To write 0.29 as a 0..1 position, pass normalized_value=0.29."`.
4. Обновить описание `fx_set_param` (`value` vs `normalized_value` с примером ошибки round-trip) и `fx_get_params` (`value` сейчас normalized).
5. **Тест приёмки:** для Pro-L, Ozone и ReaEQ: прочитать параметр через `fx_get_params`, записать его обратно каждым из способов возврата (`normalized_value`, `formatted_value`, `value` если raw) → `display` остаётся неизменным; юнит-тест схемы проверяет, что ключ `value` в ответе совпадает по единицам с ключом `value` на входе.

---

### P0-2. Фриз: стек `I_FREEZECOUNT`, ложный readback, модальный диалог и selection

#### А. Что происходит в установленной v1.4.3

Lua v1.4.3 L3077–3084:
```lua
local track, index, err = resolve_mutable_track(request.args)
if not track then return nil, err end
if request.dry_run then return dry_run_result(request, { track_index = index }) end
reaper.SetOnlyTrackSelected(track)
reaper.Main_OnCommand(41223, 0)
return { success = true, track_index = index, action = "freeze_stereo" }
```
И `track.unfreeze` (L3086–3093) аналогично с `41644`.

Последствия, все наблюдались в сессии:
- Вызов возвращает `success: true` до завершения рендера и **не читает `I_FREEZECOUNT`** вообще. Дорожка может вообще не зафризиться — агент увидит `success: true`.
- Пока REAPER показывает модальное окно `Rendering to file...`, bridge-команды отклоняются с `REAPER_MODAL_DIALOG_OPEN` (Rust собирает этот ответ через Win32-перечисление окон — `src/server.rs` L1299–1313 в repo worktree, поле `retryable: false`).
- Агент, получив ошибку/таймаут, повторяет `track_freeze`. Поскольку проверки «уже зафрижен?» нет, повторный `41223` **накладывает фриз поверх фриза**: в проекте на шинах `Ritm` (track 0), `Drum` (3), `Bass` (7) накопилось **`I_FREEZECOUNT = 3`**, а на `Pluck`, `LeadHigh`, `Pad`, `Synth` — **`I_FREEZECOUNT = 2`**. Один вызов `track_unfreeze` (`41644`) при таком стеке не гарантирует снятие всех уровней. Даже через несколько часов после работы `reaper_api_call(GetMediaTrackInfo_Value, [0, "I_FREEZECOUNT"])` возвращал `3`.
- `SetOnlyTrackSelected` меняет выделение дорожек пользователя без восстановления.
- Пустая или полностью замьюченная дорожка вызывает модальное `Render Error → Nothing to render!` — уверенность в этом подтверждается и вашим же `guide.rs` L249.

#### Б. Что уже улучшено в рабочей копии и что там ещё сломано

В repo worktree (`bridge/stainless_reaper_mcp_bridge.lua`, L3351–3529) вы уже добавили `freeze_precheck`, `allow_disk_write`, `track.freeze_batch`, `track.unfreeze_batch` и `run_with_saved_selection` — это правильные шаги, их стоит довести до продакшена.

Но в `run_freeze` (L3351–3391) остались три серьёзные проблемы:
1. **Верификация по строке чанка (`before_chunk ~= after_chunk`) даёт ложный `true`:**
   - `before_chunk` читается на строках 3357 (unfreeze) и 3378 (freeze) **до** `SetOnlyTrackSelected` (строки 3358 и 3379). Сам `SetOnlyTrackSelected` меняет флаг `selected` внутри `GetTrackStateChunk`, поэтому строки `before_chunk` и `after_chunk` различаются **всегда**, даже если `I_FREEZECOUNT` не изменился ни на единицу.
   - Даже без selection тег `<FREEZE` в чанке появляется на старте операции — он не доказывает, что аудиофайл дорендерился до конца.
2. **Неидемпотентность по `I_FREEZECOUNT` осталась:** `41223` вызывается без чтения текущего `I_FREEZECOUNT` → повторный вызов при уже идущем/завершённом фризе снова стекает фриз.
3. **Граница `run_with_saved_selection` и модальности:** `run_with_saved_selection` (L3393–3399) вызывает `pcall(restore_selected_tracks, saved)` сразу после возврата `fn`. `Main_OnCommand(41223)` в REAPER запускает модальный цикл рендера и возвращает управление при закрытии модального окна — либо раньше (пока рендер идёт внутри модального цикла). Во втором случае selection восстанавливается **пока рендер ещё идёт**, а bridge после выхода из Lua попадает в состояние открытой модалки. Кроме того, в Lua v1.4.3 / гайде написано (`src/guide.rs` L248), что модальные диалоги блокируют defer-циклы Lua/EEL2, — значит, полагаться на Lua `defer` для отслеживания окончания модального рендера нельзя.

#### В. Рекомендуемая архитектура исправления (под вашу текущую связку Rust + файловый мост + Win32)

Транспорт моста у вас файловый (`reaper_unified_bridge_data/inbox|outbox|processing|heartbeat.json`), а список модальных окон Rust уже умеет получать сам через Win32 без Lua defer (`crate::win32::modal_dialogs_json`). Это идеально подходит для надёжного фриза без блокировки клиента:

1. **Идемпотентность и точные счётчики в Lua:**
   - Всегда читать `local fc_before = reaper.GetMediaTrackInfo_Value(track, "I_FREEZECOUNT")` (и `B_FREEZESTATE`) — никаких сравнений строк `GetTrackStateChunk`.
   - Возвращать в каждом результате числовые `freeze_count_before` и `freeze_count_after` (последний заполняется при подтверждении).
   - Параметр `stack` (по умолчанию `false`): если `fc_before > 0` и `stack == false` — не вызывать `41223`, сразу вернуть `{ok = true, already_frozen = true, freeze_count = fc_before}`.
   - Для `unfreeze` параметр `target_freeze_count` (по умолчанию `0`, либо сохранённый из снапшота) — снимать фриз, пока фактический `I_FREEZECOUNT > target_freeze_count` (с лимитом итераций, например 8), проверяя `fc_after` после каждого шага.
   - Добавить `include_children` / `mode: "track" | "selected_with_children"` с явным описанием, потому что фриз родительской шины и отдельных детей вместе часто приводит к неожиданному поведению маршрутизации фризов.
2. **Двухфазный запуск + контроль со стороны Rust:**
   - Lua handler `track.freeze_start` только проверяет precheck (не мьют всего, есть тейки/миди для рендера, `allow_disk_write=true` — оставьте этот флаг), сохраняет selection, ставит `fc_before` в статус-файл джобы и планирует `reaper.defer(function() reaper.SetOnlyTrackSelected(track); reaper.Main_OnCommand(41223, 0); end)` и немедленно отвечает в `outbox` `{started: true, job_id}`. Lua не ждёт модальный цикл внутри handler!
   - Rust (`track_freeze` и `track_freeze_batch` в `server.rs`) далее ждёт **без отправки команд в заблокированный мост**:
     - каждые 300–500 мс опрашивает Win32-список модальных окон процесса REAPER (`modal_dialogs`);
     - если появилось модальное окно с заголовком `Render Error` / `Nothing to render!` или похожим — возвращает понятную ошибку с текстом и заголовком окна (и опционально `close_modal_on_error: true` по явному флагу), не делая blind retry;
     - ждёт, пока окно прогресса рендера закроется **и** heartbeat моста снова станет свежим (либо опрашивает status-файл джобы, который Lua обновляет на defer-тиках после выхода из `Main_OnCommand` — на случай, если defer тикает внутри модального цикла);
     - затем одним штатным bridge-вызовом читает фактический `I_FREEZECOUNT` и сравнивает с `fc_before` (`fc_after > fc_before` для фриза — настоящий readback!), проверяет, что файл фриза (`sample_filenames` в `track_read`) существует и его размер не меняется 2 подряд проверки подряд, и только после этого восстанавливает selection отдельной командой.
   - MCP-инструмент `track_freeze` при этом блокирует вызов до реального `done` (или поддерживает `async: true` → `{job_id}` + `track_job_status(job_id)` — читается Rust прямо с диска, как уже сделано в `bridge_get_operation_log`). Это убирает необходимость таймаутов 600/1800 с и случайных повторов при стеке.
3. **Описание инструмента должно прямо говорить правду:** в `description` написать, что `I_FREEZECOUNT` проверяется, повторный вызов идемпотентен, а на время модального рендера другие bridge-инструменты недоступны.
4. **Тесты приёмки:**
   - Тест на fake/real Lua bridge: повторный `track_freeze` по уже зафриженной дорожке оставляет `I_FREEZECOUNT` неизменным.
   - Тест, где `SetOnlyTrackSelected` меняет selection, но фриз не происходит (например подменённая цель/ошибка): верификация возвращает `false` (проверяется `I_FREEZECOUNT`, не строка чанка).
   - Интеграционный тест: `track_freeze` на реальном проекте с модальным рендером возвращает `success` только когда окно закрылось и `I_FREEZECOUNT` вырос ровно на 1; selection до и после совпадает.

---

## 3. P1 — ложная обратная связь от инструментов

### P1-1. Параметры незагруженных модулей плагина проходят `verified: true`, но звук не меняется

**Факты из сессии (проверено на Ozone 9 Advanced, v1.4.3):**
- Внутри цепочки Ozone в UI загружено 5 модулей: `Low End Focus → Stereo Imager → Dynamic EQ → Master Rebalance → Maximizer`. Модулей `EQ` и `DYN` (Dynamics) в цепочке нет.
- VST-обёртка Ozone экспортирует 649 параметров, включая все поля `EQ` (0–99), `EQ2` (129–228), `DYN` (229–341) и других отсутствующих модулей.
- `fx_set_param` на `EQ: St/M/L Gain 1` и `DYN: Global Mix` успешно менял `display` в readback (`3,50 dB`, `-22,00` и т.д.) и возвращал `verified: true`. В результате агент потратил несколько итераций полных рендеров (~2,5 мин каждый), полагая, что настраивает мастер-EQ и параллельную компрессию, тогда как на звук это не влияло вообще.
- Доказательство рендером: переключение `EQ: Bypass` (`param 0`) и `DYN: Bypass` (`param 229`) на 6-секундном сегменте давало изменение `ΔLUFS = -0,01` (шум), `ΔSide/Mid = 0,00` и `0,0 dB` во всех 5 спектральных зонах — ровно ноль влияния.
- Похожий кейс внутри реально загруженного Imager: параметр `IMG: Band 3 Width Percent` (`107`) не имел эффекта, потому что **полоса 3 была выключена внутри UI Imager** (питание полос и кроссоверы Imager не экспортируются в VST-параметры — в пространстве `IMG:` есть только `101 Bypass`, `102–103 Stereoizer`, `104 Link Bands`, `105–108 Width`). После включения полосы кнопкой `+` на графике `107` сразу заработал.

**Что это за проблема:** не ошибка REAPER API, а отсутствие у MCP механизма **проверки слышимости записи** — а `verified` называется так, будто гарантирует успех действия, хотя проверяет только хост-параметр.

**Как улучшить:**
1. В описания `fx_set_param` (и `reaper_guide`, и секции mastering в SKILL.md) добавить прямое предупреждение:
   «`verified` означает лишь, что плагин-хост вернул записанное значение при чтении. В модульных плагинах (Ozone и др.) параметры могут относиться к модулям, не добавленным в цепочку, или к выключенным полосам внутри модуля — в этом случае звук не меняется при `verified: true`. Для критичных настроек проверяй звук коротким изолированным рендером.»
2. Реализовать параметр `verify_audio: true` (или отдельный инструмент `fx_verify_audible`) в `fx_set_param`, построенный на уже существующей инфраструктуре `fx_tune_param` (у вас в `src/analysis_tools.rs` уже есть изолированный рендер фрагмента и Rust-метрики `lufs`, `band_db` и т.д.):
   - Перед записью измеряет baseline метрику на окне (`start_time`/`seconds`, по умолчанию окно вокруг курсора или громкое окно трека).
   - Применяет параметр, делает второй рендер того же окна.
   - Считает `metric_delta` (`lufs_delta`, `spectral_delta_db` по 5 зонам, `side_to_mid_delta_db`).
   - Если изменение ниже порога чувствительности (например `< 0,05 LU` и `< 0,1 dB` во всех зонах) при ненулевой заданной величине изменения параметра — возвращает в ответе `audible_effect: false` и явное предупреждение `"Parameter value changed, but audio output did not change — module/band may not be active in plugin chain"`. Опция `revert_if_silent: true` откатывает параметр к `normalized_before`.
   - Это стоит ~2 коротких рендера (15–20 с) и полностью устраняет целый класс потерь времени.

### P1-2. `measure_compare_to_reference` сравнивает несопоставимые окна и путает `seconds` с `mix_end_time`

**Живое воспроизведение на v1.4.3:**
Вызов:
```json
{"reference_path": ".../reference.mp3", "mix_start_time": 44.3, "mix_end_time": 60.77, "seconds": 10}
```
Получено в ответе (фрагменты дословно):
- `mix_metrics.loudness.duration`: **10.0** (хотя диапазон `44.3 → 60.77` — это 16,47 с!).
- `loudness`: `{"delta_lufs_mix_minus_ref": 0.72, "mix_lufs": -7.17, "reference_lufs": -7.89, "suggested_master_offset_db": -0.72}` — микс одного припева сравнивается с интегральным LUFS всего 129-секундного референса, отсюда ложный совет `-0,72 dB`.
- `dynamics_comparison`:
  `{"lra_delta": -4.5, "mix_lra": 0.4, "reference_lra": 4.9, "note": "Mix loudness range (LRA) is narrower than the reference: check bus compression amount."}`.
  LRA 0,4 LU у 10-секундного плотного припева — норма; сравнение с LRA 4,9 LU всей песни с куплетами и брейкдаунами неверно. Текстовая рекомендация `"check bus compression amount"` провоцирует агента **зажать шины/мастер компрессией там, где и так всё плотно**.

**Документационный баг схемы (проверено в `input_schema`):**
- `mix_start_time`, `mix_end_time`, `reference_start_time`, `reference_end_time` имеют **`description: null`** — агенту не подсказать смысл и взаимодействие.
- `seconds` описан как `"Mix capture length in seconds when mix_start_time/mix_end_time are omitted"`, но фактически при одновременной передаче `mix_end_time` и `seconds` победил `seconds` (взялось 10 с вместо 16,47 с) — поведение противоречит собственному описанию.

**Как исправить:**
1. В Rust-схеме (где объявлены параметры `measure_compare_to_reference` в `src/analysis_tools.rs`) дать всем `*_start_time`/`*_end_time` явные описания и приоритет: если переданы `start_time`/`end_time`, `seconds` либо игнорируется (с флагом `ignored_arguments: ["seconds"]` в ответе), либо вызов отклоняется с ошибкой `INVALID_PARAMETER` о взаимоисключении. Выберите одно поведение и сделайте его одинаковым с `analyze_file` / `measure_dynamics`.
2. Если задано окно микса и **не задано окно референса**:
   - Для сравнения LUFS и формы спектра — либо искать в референсе окно **той же длительности** с ближайшей громкостью/спектром (скользящее окно шагом 0,5–1 с, метрика близости по LUFS), возвращая `reference_matched_window: {start_seconds, end_seconds}`, либо сравнивать с указанным `reference_start_time`/`reference_end_time` и явно ставить предупреждение при неравных длительностях.
   - **Запретить вывод рекомендаций по компрессии (`note` про bus compression) при сравнении окон разной длительности** или когда окно меньше минимального для оценки LRA (например < 25–30 с). LRA определённо требует длинных окон (P10/P95 short-term на коротком фрагменте смещены). При окнах < 30 с вместо LRA-сравнения давать сравнение `micro_crest` / `crest_factor` и short-term плотности внутри окна.
   - Всегда включать в ответ `effective_window: {mix: {start_seconds, end_seconds, duration_seconds}, reference: {start_seconds, end_seconds, duration_seconds}, window_duration_mismatch: bool}` — агент сразу увидит, что сравнилось 10 с против 129 с, если mismatch всё же допущен.
3. Уменьшить шумность ответа: сейчас внутрь `mix_metrics` и референсной части вкладываются полные объекты `analyze_file` (с `harmonics` тишины/саба типа `"F1"`, списками кандидатов BPM, длинными строками). Добавить флаг `verbose: false` (по умолчанию `false`) — оставлять только нужные для сравнения метрики и список предложенных ReaEQ-бандов.

---

### P1-3. `plan.success = true` при `verified = false` в `fx_set_param`

**Где в коде (Lua v1.4.3, `fxkit.plan_fx_param`, функция `apply` L7658–7695):**
```lua
plan.success = true            -- L7690 (безусловно!)
plan.display_after = after
plan.normalized_after = round_to(landed, 6)
plan.verified = plan.exact == true  -- L7693
```
То же в рабочей копии (`plan_fx_param`).

Проверено в ответе: внутренний объект `data` содержит `"success": true` — рядом с `verified` (и верхний уровень MCP-ответа тоже `success: true`). Когда плагин не принимает значение с первой записи (`verified: false`, `exact: false`), поле `success` остаётся `true`. Агенты часто проверяют только `if result.get("success")` — и считают настройку выполненной.

**Как исправить:**
- В `apply()` ставить `plan.success = plan.exact == true` (и поле `verified` оставить тем же значением). При `not plan.exact` дополнительно добавлять `plan.error_code = "PARAM_READBACK_MISMATCH"`, `plan.warning` с `display_before → display_after` и `target` — чтобы агент понял, надо ли докрутить `normalized_value`.
- Добавить тест в `tests/` на случай мок-плагина, который меняет/округляет значение не до цели: проверка, что при `verified=false` поле `success` тоже `false` (или явно документированное `partial`, но тогда Rust `execute_mutation` не должен перетирать его в общий `success: true`).

---

## 4. P2 — эргономика, контекст и качество записи параметров

### P2-1. `fx_get_params`: фильтрация индексов, `min/max` и дочитывание без повтора первых N

**Схема в v1.4.3 (проверено):** свойства только `fx_index`, `max_results` (default 300, min 1, max 2000), `track_index`.
- Нет `offset`, нет списка индексов/имён, нет поиска по имени.
- В Ozone параметры до индекса 410 (`DYNEQ Offset Gain 6`) требуют `max_results >= 411`, а полный дамп — `max_results=2000` (649 параметров). При серии из 20 readback на мастере это сотни килобайт JSON в контекст. Если поставить `max_results` меньше индекса нужного параметра — параметр просто обрезается (`truncated: true`), приходится перезапрашивать весь список заново.
- Кроме того в `build_fx_params` (L732) `TrackFX_GetParam` возвращает 3 значения (`value, minval, maxval`), а `minval/maxval` теряются.

**Fix:**
- Добавить опциональные поля в `fx_get_params` и `take_fx_get_params`:
  - `param_indices: [int]` или `params: [int | string]` — вернуть только запрошенные параметры (с сохранением их настоящих `index`, а не переиндексацией);
  - `param` / `name_contains` — быстрый поиск одного параметра по индексу или подстроке;
  - `offset` (пропуск `offset` отфильтрованных параметров) + `min_index`/`max_index` (окно по индексам) — чтобы читать страницы без пересылки первых страниц.
- В каждый элемент добавлять `param_min`, `param_max` (из `TrackFX_GetParam` второго и третьего результата) и `enabled` не требуется — но `value`/`normalized_value`/`raw_param_value` унифицировать по P0-1.

### P2-2. `reaper_guide`: ~56,7 КБ без выбора темы — гайд не читают вовсе

**Проверено:** вызов `reaper_guide()` вернул JSON длиной **56 689 символов** (около 15–18 тыс. токенов); схема `properties: {}` — параметров фильтра нет. Сервер отдаёт его мгновенно из памяти, это хорошо, но вставлять такой массив в контекст агент не решается (в нашей сессии гайд ни разу не был вызван — из-за этого мы писали ручные Python-скрипты сравнения спектров вместо уже существующих `measure_compare_to_reference`, `fx_eq_set_band`, `fx_tune_param`, `measure_tracks`).

**Fix (самый высокий эффект на вложенный час):**
1. Добавить в `reaper_guide` аргумент `topic` (`safety`, `tracks`, `fx`, `mixing`, `mastering`, `midi`, `markers_render`, `troubleshooting`, `api`) и вернуть при вызове без аргументов **компактную версию ~4–6 КБ**: оглавление + критические «золотые правила» (топ-20 правил, которые чаще всего нарушают агенты), а полный текст раздела отдавать по `topic`.
2. Дублировать 1–3 ключевых правила **прямо в `description` самих инструментов** — их агент обязательно читает при `reaper_tool_describe`, даже если гайд не вызывал:
   - `track_freeze`: «стекает `I_FREEZECOUNT`; повторный вызов только если `I_FREEZECOUNT == 0`; на время рендера в модальном окне bridge недоступен» (после фикса P0-2 заменить на фактическую новую семантику).
   - `fx_set_param`: «`value` — в единицах отображения (dB/Hz), НЕ normalized! `value` из `fx_get_params` нормирован и сюда не передаётся — передавай `normalized_value`. `verified` не гарантирует влияние на звук у выгруженных модулей».
   - `measure_compare_to_reference`: «сравнение LRA/LUFS корректно только на сопоставимых окнах; LRA короткого припева всегда ниже LRA целого трека».

### P2-3. `script_run`: сериализация, отсутствие `json` и ловушки Lua API не описаны

Все факты ниже проверены живыми вызовами `script_run` на v1.4.3:

1. Полный `description` говорит лишь `"Captures print ... and return value"`, но не говорит **где** их искать. Агенты пишут перебор ключей (`data.return`, `data.result`, `return`, `result`...), тогда как фактический ответ — строго `data.return_value` (значение) и `data.output` (`print`), плюс `data.ran`, `data.return_count`, `data.timeout_seconds` (Lua v1.4.3 L14659–14664). Достаточно одной фразы в описании с JSON-path.
2. Берётся **только первое** возвращаемое значение: `if results.n >= 2 then retval = safe_value(results[2]) end` (L14657). `return a, b` молча теряет `b` — стоит указать в описании «return exactly one value/table/string».
3. Все Lua-таблицы конвертируются через `json.object(out)` после `out[tostring(k)] = ...` (L14649–14652): **даже массивы возвращаются как JSON-объекты со строковыми ключами** — проверено: `return {array_style = {1,2,3}}` вернуло `{"array_style": {"1": 1, "2": 2, "3": 3}}`. Агент, ожидающий JSON-список `[1,2,3]`, падает на индексации `arr[0]`. Варианты: писать в описании «return a JSON-encoded string yourself if you need exact JSON arrays» ИЛИ доработать `safe_value`: проверять, является ли таблица чистой последовательностью `1..#t` (`#t > 0` и ключи только `1..#t`), и тогда собирать настоящий массив (с сохранением строковых ключей для словарей). Это маленький фикс на 10 строк, который делает поведение естественным.
4. В песочнице `script_run` **нет модуля `json`**: проверено — `type(json)` возвращает `"nil"` (`json.encode` недоступен). В описании сейчас перечислены только заблокированные `defer/atexit/runloop/_G/package/debug.sethook/os.exit/os.execute`, но не сказано, какие модули доступны (`string`, `table`, `math`, `io`...), а `json` недоступен. Агент, пытаясь вернуть чистый JSON массив из п.3, естественно пишет `return json.encode(t)` → runtime error `attempt to index nil`. Указать явно: «`json` is not exposed in sandbox; return plain Lua strings/tables or build JSON strings with string.format/table.concat» (или, лучше, экспортировать в песочницу безопасные чистые функции `json.encode`/`json.decode` — это чистая сериализация без доступа к ОС и мосту, никакой угрозы песочнице!).
5. Классическая ловушка Lua ReaScript с множественными возвращаемыми значениями: проверено — `reaper.GetTrackName(tr)` возвращает **2 значения `(boolean, string)`** (`a = true`, `b = "Ritm"`). Написав `local name = reaper.GetTrackName(tr)`, получаешь boolean `true` (у нас в логе имя дорожки стало строкой `"true"`, и мы чуть не запутались в индексах мьюта). Добавить в раздел Lua-гайда/описания `script_run` заметную подсказку про multi-return (`GetTrackName`, `GetTrackFXName` и др. — `local _, name = ...`).

### P2-4. `fx_set_param` для числовых/строковых `value` без пост-записной доводки

Проверено: на Ozone `DYNEQ Gain` запись `fx_set_param(value=-6)` дала readback **`display = -6,60 dB`** (`normalized_value = 0.52` вместо ожидаемых `0.5333`). Запись через `normalized_value` с задержкой 3–5 с и повтором при несовпадении ложилась точно (`-5,00`, `-11,00`, `9,50 dB` — 100 % совпадение после 1–2 проходов).

Причина в логике `fxkit.continuous_value` (repo worktree L8307–8358, в v1.4.3 та же схема):
- Строится сетка из 101 точки (`k/100`) и вызывается `display_at` (которая пишет `SetParamNormalized` и **сразу** читает `FormatParamValue`).
- У Ozone внутреннее обновление отображения/кривой параметра может отставать или происходить не синхронно с вызовом — на бисекции из 50 итераций внутри сеточного интервала эти ошибки чтения сдвигают выбор точки.
- Затем `apply()` делает **одну** запись итогового `target_norm` и заканчивает, несмотря на то что реальный `landed` (`iface.get_norm(p)`) отличается от `target_norm`.

**Fix (проще и надёжнее, чем текущая 101-точечная бисекция для сложных VST):**
1. Для числовых `value` в display units: пробуем аналитическую нормализацию через `minval/maxval` (`TrackFX_GetParam` 2-е/3-е значения) + одну проверку линейности между текущей точкой и центром; для нелинейных шкал (частоты Hz, степени ratio) — локальный ньютон/secant метод **на фактических парах `(landed_norm, display_number)`**, а не на теоретической сетке.
2. После основного `iface.set_norm` всегда выполнять **post-write refinement loop (до 3–4 итераций)**, если `math.abs(landed - target_norm) > 1e-4` и поле параметра continuous: поправка `target_norm_new = target_norm + (target_norm - landed)` с клампом `0..1`, паузой малого ожидания или повторным чтением перед следующей записью. Каждая итерация записывается в `plan.attempts`, а в ответе видно `attempts: 2`, `verified: true`. Это делает `value` в dB/Hz честно работающим и на Ozone.

---

## 5. Аналитика и сравнение с референсом: согласованность данных

### P2-5. Одинаковые названия полос с разными частотами и отсутствие эхо-окна

- В `analyze_file.perceptual_zones` используются 5 зон: `sub` 20–120 Гц, `low_mid` 120–400 Гц, `mid` 400–2000 Гц, `presence` 2–5 кГц, `air` 5–20 кГц.
- В `measure_stereo_width.bands` — 8 полос с частично теми же именами: `sub` 20–60 Гц, `bass` 60–120 Гц, **`low_mid` 120–350 Гц** (не 400!), **`mid` 350–1000 Гц** (не 2000!), `upper_mid` 1–2,5 кГц, `presence` 2,5–5 кГц (не 2–5 кГц!), `brilliance`, **`air` 10–20 кГц** (не 5–20 кГц!).
- Агент, сводя таблицу «тональный баланс + стереоширина против референса», легко кладёт в одну строку `low_mid` из 120–400 Гц и `low_mid` из 120–350 Гц как будто они одно и то же. Мы сами столкнулись с этим при сведении таблиц.
- В схемах `analyze_file` (`start_time`, `end_time` — описание есть) и особенно `measure_dynamics` (`start_time`/`end_time` описаны как `"Window end in project seconds"`) не разъяснено, что для входа `path` это секунды от начала файла. В ответе есть `duration_seconds`, но нет явного поля `effective_start_time`/`effective_end_time` — при неожиданном игнорировании окна это трудно заметить. (Проверено: для `measure_dynamics` с `path` окно применяется — интегральный LUFS считается по срезу, а таймстампы `loudest_10s_window` при этом отсчитываются от начала среза, что тоже стоит пояснить: `start_seconds` относителен к файлу или к срезу? В ответе при срезе с 44,3 с получили `start_seconds: 0.9` — то есть **относительно начала среза**, что может запутать при наложении таймлайна на проект!).

**Fix:**
- В каждом объекте анализа (`analyze_file`, `measure_dynamics`, `measure_stereo_width`, `measure_compare_to_reference`) возвращать блок `source_window: {start_seconds_in_file, end_seconds_in_file, duration_seconds, project_start_seconds_if_rendered}`.
- В описаниях `start_time`/`end_time` явно указывать: «для `path` — секунды от начала аудиофайла; для рендера REAPER — секунды таймлайна проекта».
- Либо привести наборы полос к одному профилю с аргументом `band_profile: "zones5" | "stereo8" | "full"`, либо во всех ответах включать `range_hz` (он уже есть и там, и там — хорошо) и добавлять в `reaper_guide`/описания явную заметку, что 5 зон и 8 полос не совпадают по границам. В `measure_compare_to_reference` проверить, чтобы `resolution: "1/3"` по умолчанию сравнивал одинаковые центральные частоты и в возвращаемых спектральных дельтах всегда был `center_hz`/`freq_hz` (агенту не приходилось сопоставлять массивы по порядковому номеру — проверить, есть ли `center_hz` в `deltas`: в нашей сессии мы предпочли `analyze_file` напрямую, где `center_hz` гарантированно есть).

### Новый полезный инструмент: `compare_audio_files` (офлайн A/B двух файлов на диске)

Частая задача мастеринга: сравнить **два уже отрендеренных WAV с диска** (например `master_before.wav` и `master_after.wav`, или стем `bass.wav` и `reference` в срезе) без повторного рендера из REAPER. Сейчас для этого приходится вызывать 2–3 инструмента дважды и самому писать Python с numpy для нормализации и таблицы дельт.

Инструмент (чистый Rust, без обращения к REAPER, по образцу `analyze_file`):
`compare_audio_files(path_a, path_b, start_time_a?, end_time_a?, start_time_b?, end_time_b?, normalize: "lufs" | "power" | "none", resolution: "1/3" | "1/1")`
Возвращает одну компактную таблицу:
- LUFS A/B и дельта, LRA, micro-crest, crest, PLR, true peak;
- нормированные дельты 5 зон + массив 1/3 октав `{center_hz, delta_db}` с нормализацией мощности/громкости по выбору `normalize`;
- дельту `side_to_mid_db` и `correlation` по стерео-полосам (с указанием `range_hz`);
- автоматически выставляет `window_mismatch_warning`, если эффективные длительности сравнения отличаются более чем на 5 %.

Это напрямую избавляет от самой частой ошибки в этой области (сравнение разных длительностей и ненормированных dBFS).

---

## 6. Feature: `fx_tune_multi` — мультипараметрический подбор под референс

В плагине уже есть отличный `fx_tune_param` (проверенная схема: один `param` → одна метрика `lufs_i`, `true_peak`, `band_db` и т.д., рендеры фрагмента, метод секанс/скобок, `dry_run`). Но реальные задачи мастеринга и ширины многомерны:

- Настроить 3–4 ширины полос Imager так, чтобы `side_to_mid_db` попали в целевые значения по 6–8 полосам и не упала корреляция ниже заданной.
- Настроить 2–3 полосы мастер-EQ и gain лимитера так, чтобы зоны спектра совпали с референсом, а интегральный LUFS держался в допуске, true peak ≤ −1 dBTP и micro-crest не падал ниже порога.

В этой сессии мы делали это внешним Python-скриптом:
1. Поставили все ширины в 0 %, сделали базовый сегментный рендер → измерили вектор `side_to_mid_db` (8 значений).
2. По очереди качали каждый параметр на `+80 %`, делали рендер → получили матрицу отклика `A` (8×4) приращений side/mid на каждую полосу.
3. Решали `base + A·w ≈ target` перебором с регуляризацией ширин, проверяли кандидата контрольным рендером и корректировали вручную за 2 прохода.
Для этого понадобилось несколько самодельных скриптов и ~10 рендеров. Это прямой кандидат на нативную функцию внутри плагина, где рендер и измерения уже написаны в Rust.

**Предлагаемый интерфейс `fx_tune_multi`:**
```json
{
  "track_index": -1,
  "params": [
    {"fx_index": 0, "param": 105, "min_norm": 0.05, "max_norm": 1.0},
    {"fx_index": 0, "param": 106, "min_norm": 0.0,  "max_norm": 1.0}
  ],
  "targets": [
    {"metric": "band_side_mid", "band_name": "bass",    "value": -16.4, "weight": 1.0},
    {"metric": "band_side_mid", "band_name": "low_mid", "value": -11.6, "weight": 1.0},
    {"metric": "lufs_i", "value": -7.89, "weight": 0.5}
  ],
  "constraints": [
    {"metric": "true_peak", "max": -1.0},
    {"metric": "min_band_correlation", "band_name": "low_mid", "min": 0.65}
  ],
  "start_time": 44.3, "seconds": 16,
  "max_renders": 16, "step_norm": 0.15,
  "restore_best": true
}
```
**Реализация внутри существующей архитектуры (`analysis_tools.rs`):**
- Использовать уже существующие функции изолированного рендера фрагмента и нативного Rust DSP (LUFS, спектр, добавить в него функцию M/S-ширины по тем же 8 полосам, что в `measure_stereo_width` — она уже есть в `audio_dsp.rs`!).
- Фаза 1 (линейный зонд): `1 + N` рендеров (`N = #params`) — измерить вектор целевых метрик в стартовой точке и сдвиг каждого параметра на `step_norm` → построить матрицу Якоби `J`.
- Фаза 2: демпфированное решение наименьших квадратов (или координатный спуск с золотым сечением для малого `N`) с проекцией на границы `[min_norm, max_norm]` и штрафом за нарушение `constraints`. Каждый кандидат проверяется 1 рендером в пределах `max_renders`. При нелинейности (как отрицательные ширины Imager) алгоритм естественно обновляет Якоби в текущей точке на 2-й итерации.
- Всегда завершать записью лучшего найденного набора параметров (`restore_best: true`) и его финальным readback, возвращать историю `renders_done`, `best_score` и итоговые значения целей vs цели.

Ожидаемая ценность: для пользователей сведения это один из самых «магических» инструментов агента — докрутка под референс перестаёт быть ручным перебором в чате.

---

## 7. Что уже реализовано сильно (не ломать, использовать в документации)

Важно отметить вещи, которые в реальной сессии показали себя отлично:
- **Нативный Rust DSP без внешних процессов и без засорения проекта:** `analyze_file(path)` декодирует файл с диска и не создаёт треки в проекте — за сессию сделали десятки вызовов без единого мусорного трека. Метрики ITU-R LUFS / true peak (4x) / flat-top / резонансы совпадали с ожиданиями и помогали принимать точные решения.
- **`measure_stereo_width`** — отличные метрики `side_to_mid_db`, `correlation`, `mono_folddown_loss_db` по полосам. Именно они позволили отказаться от фазового Stereoizer и настроить 4 полосы Imager без потери моно-совместимости.
- **`measure_dynamics`** с метрикой `micro_crest_20ms_median_db` и окнами `loudest_3s/10s/30s` — очень информативная замена наивному «peak minus RMS», отлично показала разницу между макро-LRA и плотностью транзиентов припева.
- **`project_backup(path)`** — проверено: создаёт копию `.rpp` по указанному пути **без смены активного файла проекта**. Это безопасный способ бэкапов, оставьте его семантику в описании (она уже хорошо сформулирована).
- **`track_read` / `track_write`** — отличное объединение разрозненных `track_get_*`/`track_set_*`: один инструмент чтения состояния, `action="peak"` для метров, `action="monitor"` для мониторинга входа, `track_batch_configure` для пачки дорожек. Стоит лишь добавить в `track_read` поля `freeze_count` (`I_FREEZECOUNT`) и `recmon` (`I_RECMON`) — сейчас их там нет (`track_read list` возвращает `armed`, но не `recmon` и не `freeze_count`), из-за чего агент снова идёт в Lua. Добавление этих двух полей в `track.get_all`/`track_read` сразу закроет 90 % диагностических Lua-скриптов.
- **`fx_show_ui`**, **`fx_get_chain`**, **`fx_list_project_file`** — полезные и предсказуемые инструменты. Проверено: `fx_get_params` и `fx_set_param` **не открывают окна FX и не меняют фокус открытого окна** (`TrackFX_GetOpen` и `GetFocusedFX` проверены до и после вызова — флаги неизменны), это хорошо для фоновой работы, пока пользователь смотрит другой плагин.
- **`bridge_get_operation_log`** — чтение журнала операций с диска при зависшем мосте/модальном диалоге (`operations.jsonl` с `outcome_unknown` и `diagnosis_hint`, описание в `src/guide.rs` L377–384). Это правильная архитектура диагностики — именно такой подход «не трогать зависший REAPER, читать диск» стоит перенести и на мониторинг задач фриза/рендера из P0-2.
- **`reaper_api_list` + `reaper_api_call`** (569 методов, `track_index` целым числом) — быстрая и типизированная альтернатива Lua для одиночных вызовов (`args: [0, "I_FREEZECOUNT"]` отработало в `engine: "eel2"` за доли секунды). Доработка: в сообщении `"reaper.api_call: invalid arguments for method (check reaper.api_list inputs)"` добавлять индекс и имя неправильного аргумента и ожидаемый `kind` (сейчас агенту приходится вручную сопоставлять весь массив `args` с `reaper_api_list`).

---

## 8. Предлагаемый порядок работ

**Этап 1 — «вечер безопасности» (P0/P1 быстрые фиксы без смены архитектуры):**
1. Развести единицы `value` в `fx_get_params`/`fx_set_param` и переименовать `plan.value` в ответе (P0-1) + юнит-тест round-trip.
2. `plan.success = plan.exact` в `plan_fx_param` (P1-3).
3. Исправить условие `seconds` vs `mix_end_time` и запретить `note` про bus compression при разной длительности окон в `measure_compare_to_reference` + заполнить `description` полей `*_start_time`/`*_end_time`/`skip_postprocessing` (P1-2, P2-5).
4. Добавить `freeze_count` и `recmon` в `track_read` и написать в описании `track_freeze`/`track_unfreeze` правду о текущем поведении (не оставлять обещаний, которых нет в сборке).
5. Обновить `script_run` описание (`data.return_value`, один return, строковые ключи таблиц, отсутствие `json`, multi-return `GetTrackName`) и `fx_set_param` описание (предупреждение про `verified` и выгруженные модули) — плюс короткий `reaper_guide(topic=...)`.

**Этап 2 — надёжный фриз и звуковая верификация:**
6. Переписать `track.freeze`/`track.unfreeze` (и batch-версии в рабочей копии) на `I_FREEZECOUNT` вместо diff строк чанка, с идемпотентностью и двухфазным контроллером на Rust/Win32, проверяющим закрытие модального окна и фактический рост счётчика фриза (P0-2).
7. Добавить `param_indices`/`offset`/`min_value`/`max_value` в `fx_get_params` (P2-1) и post-write доводку `fx_set_param` (P2-4).

**Этап 3 — умная мастеринг-аналитика:**
8. `verify_audio` в `fx_set_param` (P1-1), единый `source_window` во всех анализаторах и `compare_audio_files` (P2-5).
9. `fx_tune_multi` (F-1) на базе существующего движка `fx_tune_param` и M/S DSP из `measure_stereo_width`.

И синхронно с Этапом 1 — **свести `D:\soft-projects` и исходники поставляемого v1.4.3 в одну ветку сборки**, чтобы репозиторий, `reaper_guide` и бинарник больше не расходились.
