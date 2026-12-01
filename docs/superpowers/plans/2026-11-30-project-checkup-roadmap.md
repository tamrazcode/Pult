# Циклы по Project Checkup Roadmap

Порядок задач задан разделом 3 `docs/PROJECT_CHECKUP_AND_ROADMAP.md`.
План, тесты и ревью ведёт Codex, реализацию — OpenCode Go DeepSeek V4.1 Flash 1017.

## P0-1. Одноразовое разрешение терминала

- [x] Проследить выдачу разрешения и проверку перед запуском. Оба действия идут последовательно в одном ACP turn loop.
- [x] Подтвердить регрессию тестом `terminal_allow_once_is_consumed_in_restricted_modes`. На исходной реализации повторная проверка успешно авторизовалась и тест упал.
- [x] Добавить лимит использования для `execute`. Одноразовое разрешение списывается перед попыткой создания терминала в Supervised и Auto Edit. Ревью Codex завершено. DeepSeek прогнал 12 тестов модуля permissions.
- [x] Проверить Rust, сборку и изменения, отметить P0-1 в roadmap.

Clippy с `-D warnings`, полный набор тестов Rust и `pnpm.cmd tauri build --no-bundle` прошли.

P0-1 закрыта коммитом `38fc8c7`.

## P0-2. Канонические границы рабочего каталога

- [x] Сверить путь проверки политики с маппингом файлового sandbox.
- [x] Подтвердить регрессию на новом абсолютном пути внутри каталога. До фикса `AutoEdit` возвращает `Ask` вместо `AutoResolve`.
- [x] Переиспользовать маппинг `resolve_against_root` в `in_workspace`. Сверять ближайшего канонического предка с каноническим корнем за один проход. После запрета `..` восстановление отсутствующего хвоста пути не требуется. Переходить к родителю только при `symlink_metadata → NotFound`, чтобы не считать неразрешимую ссылку новым файлом. Проверку файловых грантов оставить на прежнем помощнике. Ревью Codex завершено, 13 тестов модуля прошли.
- [x] Проверить Rust и сборку и отметить P0-2 в roadmap. Clippy с `-D warnings`, полный набор тестов Rust и `pnpm.cmd tauri build --no-bundle` прошли.

P0-2 закрыта коммитом `0107c75`.

## P0-3. Проверка UNC до файловых операций

- [x] Найти точки входа. UNC может дойти до файловых операций через `safe_path`, проверку политики, проверку гранта записи и IPC с произвольными путями вложений.
- [x] Добавить лексическую проверку UNC с исключением для совпадающего сетевого ресурса явно выбранной рабочей папки. Нативный выбор файла пользователем сохраняет доступ к выбранному ресурсу. IPC проверки и чтения переданных путей отклоняет UNC до обращения к ФС. DeepSeek внёс правки до таймаута, Codex проверил diff. Оба целевых теста прошли.
- [x] Подтвердить регрессию без сетевых обращений. Исходный код обрабатывает сетевой синтаксис общим отказом на отсутствующем локальном корне. Тест требует явного лексического отказа до проверки корня.
- [x] Проверить Rust и сборку, отметить задачу в roadmap. Clippy с `-D warnings`, полный набор тестов Rust и `pnpm.cmd tauri build --no-bundle` прошли.

P0-3 закрыта коммитом `7b184f2`.

## P0-4. Корень локального предпросмотра и CSP для SVG

- [x] Сверить путь навигации и подтвердить регрессию. Существующий тест loopback-сервера запрашивает обычный SVG, GET до исправления не возвращает CSP.
- [x] Выбирать и канонизировать рабочую папку до проверки файла. Использовать корень треда или глобальную рабочую папку для абсолютного пути без треда. Ошибки выбора корня возвращать через существующий IPC-код. Проверять `..` и неоднозначный путь с диском до присоединения к корню Windows. Добавить CSP для SVG в общую функцию заголовков GET/HEAD. Ревью Codex завершено, 8 тестов браузера прошли.
- [x] Провести ревью, проверить Rust и сборку, отметить задачу в roadmap. Clippy с `-D warnings`, полный набор тестов Rust и `pnpm.cmd tauri build --no-bundle` прошли.

P0-4 закрыта коммитом `48a5ce4`.

## P0-5. Подстановки при импорте MCP JSON

- [x] Сверить путь импорта и подтвердить регрессию. `split_secrets` вызывается для stdio env и HTTP/SSE заголовков. Тест с синтетической переменной окружения падает на исходном коде.
- [x] Не читать окружение при обработке шаблона. Сохранить ключ с пустым значением, а явные значения и обычные поля обрабатывать как прежде. Ревью Codex завершено, 6 тестов импорта прошли.
- [x] Провести ревью и проверить Rust и сборку, отметить задачу в roadmap. Clippy с `-D warnings`, полный набор тестов Rust и `pnpm.cmd tauri build --no-bundle` прошли.

P0-5 закрыта коммитом `c5a4d36`.

## P0-6. Рабочий каталог ACP-процесса

- [x] Сверить путь `SpawnConfig.cwd` и подтвердить регрессию. Существующий Node-мок копируется в уникальный временный каталог, ACP получает только имя скрипта. До исправления initialize завершается ошибкой.
- [x] Передать `cwd` в общую команду ACP перед spawn как в Pi RPC. Сохранить интерпретацию относительного `PULT_MOCK_AGENT` как пути от процесса Pult, преобразовав только выбранный путь мока в абсолютный и применив `clean_verbatim`. Ревью Codex завершено. Golden-тесты 12 прошли, 1 замер штатно пропущен.
- [x] Провести ревью, проверить Rust и сборку, отметить задачу в roadmap. Clippy с `-D warnings`, полный набор тестов Rust и `pnpm.cmd tauri build --no-bundle` прошли.

P0-6 закрыта коммитом `1dd31be`.

## P0-7. Хвост отчёта субагента

- [x] Сверить путь отчёта и подтвердить регрессию. Существующий тест SQLite сохраняет короткий отчёт, ровно 8000 символов, отдельные финальные дельты и большую финальную дельту. До исправления длинный отчёт сохраняет начало.
- [x] Читать дельты по убыванию seq, ограничивать накопленный хвост Unicode-символами и разворачивать дельты перед форматированием. Признак усечения передаётся отдельно. Старый приватный `truncate` и его тест префикса удалены, проверки фактического лимита отчёта сохранены. Ревью Codex завершено, 10 тестов оркестратора прошли.
- [x] Провести ревью, проверить Rust и сборку, отметить задачу в roadmap. Clippy с `-D warnings`, полный набор тестов Rust и `pnpm.cmd tauri build --no-bundle` прошли.

P0-7 закрыта коммитом `4132616`.

## P0-8. Черновик при создании ветки сообщения

- [x] Сверить путь действия и подтвердить регрессию. При смене `pendingThreadId` тест видит исходный черновик, но запись для новой ветки отсутствует.
- [x] Записать черновик по ID новой ветки до навигации. Удалить глобальную подстановку текста. Для кнопки скрипта проекта перенести подстановку в черновик её треда и сохранить адресный фокус Composer. Ревью Codex завершено, 62 целевых теста прошли, 2 штатно пропущены.
- [x] Провести ревью, проверить typecheck, lint, Vitest и сборку, отметить задачу в roadmap. Все команды прошли. ESLint выдал одно предупреждение в `TerminalPane.tsx`.

P0-8 закрыта коммитом `a5dd675`.

## P1-1. Соединения SQLite и блокирующие IPC

- [x] Сверить операции записи, чтения и IPC. Тест дисковой БД подтверждает, что чтение не успевает завершиться, пока транзакция держит пишущий mutex.
- [x] Открыть два read-only соединения после миграций WAL, выдавать свободное соединение на время операции. Оставить in-memory и базы без WAL на одном соединении. Перевести чистые чтения на читателей, сохранить выдачу seq и смешанные транзакции на писателе. Читать весь usage-отчёт из одного снимка. Оба теста конкурентного доступа и фокусный набор Store прошли.
- [x] Перевести 35 синхронных SQLite, дисковых и процессных команд из `ipc/mod.rs` на `async` и `spawn_blocking`, сохранив входы и успешные ответы. Сериализовать прежние операции изменения метаданных вместе с их событиями, provider save/detect и обновление карты разрешений. Чтения и внутренние записи рантайма не участвуют в очереди IPC. Ревью Codex завершено, `cargo check --lib --tests` прошёл.
- [x] Провести ревью, проверить независимость читателей и писателя, полный Rust-прогон и сборку. Тесты двух читателей, снимка, записи и blocking worker, Clippy и сборка Tauri прошли. Пункт отмечен в roadmap.

P1-1 закрыта коммитом `390d1c8`.

## P1-2. Индексы SQLite и счётчики очереди делегаций

- [x] Сверить текущую схему и подтвердить регрессию. `EXPLAIN QUERY PLAN` показывает сканирование общего индекса events для отчёта, частичного индекса ещё нет.
- [x] Добавить отдельную миграцию v10 с частичным usage-индексом `(run_id, seq)` в порядке ASC, индексами делегаций и тредов. Старый индекс сортировки удаляется условно, поскольку тестовая схема v3 его не содержит. `EXPLAIN QUERY PLAN` подтвердил использование частичного индекса без дополнительной сортировки.
- [x] Получать список делегаций для IPC и `queuedCount` одним запросом, сохранив сортировку, IPC-форму и фильтр незахваченных сообщений. Тест проверяет независимость от очереди родителя и исключение назначенной записи. Ревью Codex завершено, все 42 теста Store прошли.
- [x] Провести ревью, проверить план запроса и совместимость миграции, Rust и сборку. Clippy с `-D warnings`, полный набор тестов Rust и сборка Tauri прошли. Пункт отмечен в roadmap.

P1-2 закрыта коммитом `d30fd20`.

## P1-3. Компакция событий, бюджет IPC и изображения истории

- [x] Сверить путь завершения запуска и подтвердить регрессию. После terminal commit соседние дельты остаются отдельными строками.
- [x] В транзакции завершения склеивать соседние текстовые дельты одного типа с сохранением последнего seq/id/ts, начала мыслей, барьеров и лимита. UI заменяет частичный префикс полным компактным снимком и игнорирует покрытые им поздние дельты. Регрессии обеих сторон прошли.
- [x] Считать JSON-байты без промежуточных строк и читать хранимое событие в типизированный вид без промежуточного дерева Value. Сохранены очередность ограничения IPC и обработка старых строк. Сравнение точного размера с serde проходит на экранированном и Unicode-тексте.
- [x] Сохранять файлы атомарно под `attachments/history-<sha256>`. Старые inline-события читаются, крупные допустимые изображения при открытии становятся ссылками без изменения SQLite. UI подгружает только видимые строки и восстанавливает байты до повтора. Проверены лимит 10 МБ, повторное использование файла, предпросмотр и retry.
- [x] Ревью завершено. В тесте 4096 соседних дельт сохраняются одной строкой с полным текстом и отдельным терминальным событием. Clippy с `-D warnings`, полный набор тестов Rust, typecheck, lint, Vitest и сборка Tauri прошли.

## P1-4. Git-сводка, время жизни процессов и чекпоинтов

- [x] Подтвердить регрессии. Сводка увеличивает число объектов с 5 до 7, exclude ломается в linked worktree, удаление треда оставляет его ref, автоматический чекпоинт сохраняет 33 refs треда при лимите 32.
- [x] Сводка использует статус с NUL-разделителями и счётчики Git. Неотслеживаемые пути попадают во временный индекс одной пакетной командой без записи объектов. Потоковый отпечаток сохраняет `patchHash` при staging того же содержимого. Фикстура с 1000 файлами подтверждает счётчики и неизменность базы объектов.
- [x] Git-команды завершаются при отмене. Временный индекс и lock-файл удаляются при выходе, в том числе в тесте отмены. Exclude разрешается через `rev-parse --git-path`, проверено в linked worktree.
- [x] После удаления треда удаляются refs его запусков и запусков потомков. Автоматический чекпоинт сохраняет 32 последних существующих refs треда. Проверены отказ safe delete, разделяемый репозиторий, сохранение резервного ref и пакетное удаление без разыменования символических refs.
- [x] Ревью Codex завершено. Clippy с `-D warnings`, Rust (406 прошли, 2 пропущены), typecheck, lint, Vitest и сборка Tauri прошли. Пункт отмечен в roadmap.

P1-4 закрыта коммитом `a1bb02f`.

## P1-5. Виртуализация Sidebar

- [x] Подтвердить регрессии. На 100 проектах и 3000 тредах исходная группировка читает `projectId` 303 000 раз, Sidebar монтирует 3000 ссылок, индекс ожидания отсутствует.
- [x] Группировка читает `projectId` один раз на тред. На фикстуре 100 проектов и 3000 тредов число чтений снизилось с 303 000 до 3000. Названия обрезаются средствами CSS, текст остаётся в DOM.
- [x] Sidebar монтирует видимые строки с запасом. В тесте на 3000 тредах смонтировано менее 100 ссылок, прокрутка открывает дальние строки и сохраняет фокус и текст редактируемого имени. Виртуализатор переиспользует позиции при прокрутке, тест пакетных измерений подтверждает, что DiffPanel сохраняет позицию.
- [x] Стор пересчитывает только треды с изменившимся ожиданием. Проверены раннее подтверждение, гидратация, продвижение вопроса из очереди, удаление треда и стабильность множества при обычных дельтах.
- [x] Ревью Codex завершено. Typecheck, lint, Vitest и сборка Tauri прошли. Пункт отмечен в roadmap.

P1-5 закрыта коммитом `564238b`. Доставка результата сборки автоматически запустила следующий ход.

## P1-6. Ограничение кэша истории и линейная свёртка

- [x] Подтвердить регрессии: 10 000 поисков строк инструментов, 1999 итераций по прежним ID, история остаётся в сторе, фоновая дельта вызывает рендер текущего треда. Отдельно воспроизведено удержание тела Git-патча.
- [x] Одна свёртка используется для батча, истории и чистого одиночного редьюсера. На 200 смешанных батчах результат совпал со старым редьюсером. Фикстура с 10 000 событиями сохранила все 5000 строк инструментов за 0 линейных поисков, предыдущие представления остаются иммутабельными.
- [x] Дедупликация связывает множество ID с опубликованным представлением запуска. В 2000 одиночных батчах нет копирования старых ID. Проекция полных файловых диффов удалена, события продолжают обновлять Git, уведомления и настройки провайдера.
- [x] История хранится для активных и последних 15 посещённых тредов. Проверены повторное открытие, поздние события, сохранность пользовательского состояния и активных запусков. Вытеснение также освобождает тела Git-патчей и игнорирует запоздавшие ответы на прежние запросы.
- [x] MessagesTimeline подписан на представления текущего треда. Тест React Profiler подтверждает отсутствие рендера от фоновой дельты. Строки завершённых запусков переиспользуются.
- [x] Ревью Codex завершено. Typecheck, lint, Vitest и сборка Tauri прошли. Пункт отмечен в roadmap.

P1-6 закрыта коммитом `6b7805b`.

## P2-1. Завершение терминалов, процессов и шлюза

- [x] Подтвердить регрессии. Созданный ACP-терминал не входит в Job Object, PTY после exit удерживает живое состояние, UI теряет код выхода до create, stdio получает только настроенный PATH без префикса toolchain.
- [x] Привязать ACP-терминал к Windows Job Object или группе процессов Unix и освободить терминалы при завершении приложения. Членство в Job Object проверено нативным тестом Windows.
- [x] Ограничить очередь и размер пачки вывода PTY. Отдавать последние байты перед выходом, убирать живые хендлы, хранить только метаданные завершённых вкладок.
- [x] Согласовать быстрый выход сеанса с ответами создания и перечитывания списка в UI. Тесты покрывают оба порядка IPC-ответов.
- [x] Добавить путь toolchain в MCP stdio и скрыть окно `taskkill`. Изолированный тест подтверждает приоритет toolchain над настроенным PATH.
- [x] Останавливать терминалы, фоновые задачи и шлюз при выходе приложения, сохранить штатное автопробуждение. Тесты фонового процесса и шлюза прошли.
- [x] Провести ревью, прогнать Rust, фронтенд и сборку Tauri. Отметить roadmap и закоммитить.

Фронтенд: typecheck и lint прошли. Vitest: 628 прошли, 14 пропущены.

Промежуточный прогон Rust `bg-1796082493821-15`: Clippy прошёл, 411 тестов прошли, 2 пропущены.

Проверка ConPTY после сохранения двухсекундного ожидания EOF: четыре нативных теста прошли.

Финальный прогон `bg-1796083508216-18`: Clippy с `-D warnings`, все Rust-тесты `--lib` и `pnpm.cmd tauri build --no-bundle` прошли. Пункт отмечен в roadmap.

## P2-2. Non-blocking sandbox, pi_rpc caps, async kill & per-server McpGateway lock

- [x] Regression tests confirmed failing before fix (`bg-1796084027257-19` & `task-111`): `sandbox_read_rejects_oversized_file`, `sandbox_write_rejects_oversized_content_and_preserves_existing_file`, `sandbox_write_caps_oversized_diff`, `set_instances_drops_warm_conn_and_rejects_inflight_warmup_with_old_config`, `pi_tool_payloads_above_256kb_are_truncated_with_acp_marker`, `initialize_of_one_server_does_not_block_another_server`.
- [x] Moved `read_file_sandboxed` and `authorize_write` + `write_file_sandboxed` + `TextDiff` to `tokio::task::spawn_blocking` with `MAX_SANDBOX_FILE_BYTES` (10 MiB), `MAX_SANDBOX_DIFF_INPUT_BYTES` (1 MiB) and `MAX_SANDBOX_DIFF_BYTES` (256 KiB), preserving existing files on rejection.
- [x] Added `kill_async` (`AcpConn`, `PiRpcConn`, `AgentConn`), `kill_run_async`, and `shutdown_agents_async` on blocking threads; capped `pi_rpc.rs` tool payloads to 256 KiB (`cap_tool_payload_with_limit`) and `stderr` lines to 4 KiB prior to buffering (`read_capped_line`).
- [x] Replaced global `initialize_lock` in `McpGateway` with per-`server_id` locks preserving generation/close checks; added `warm_generations` and `inner.warm` invalidation in `set_instances` (rejecting stale in-flight warmups).
- [x] Reviewed diffs, passed full checks (`bg-1796084698562-20`: `cargo clippy --all-targets -- -D warnings`, `cargo test --lib`, `pnpm.cmd tauri build --no-bundle`), and marked P2-2 in roadmap.

Final run `bg-1796084698562-20` passed with exit code 0.

## P2-3. Frontend races & UX fixes

- [x] Regression tests confirmed failing before fix (`bg-1796085538941-21`, `bg-1796085539319-22`): `tests/thread-search-scrubber.test.tsx`, `tests/bottom-terminal.test.tsx`, `tests/git-store.test.ts`, `tests/thread-route-cache.test.tsx`, `tests/run-events.test.ts`, `tests/command-palette.test.tsx`, `tests/providers-warmup.test.tsx`, and `emit_run_events_includes_thread_id_on_payload`.
- [x] Excluded `[data-search-ignore]` (`ThinkingAscii`, `WorkingTimer`) mutations from `ThreadSearchBar`'s `MutationObserver`.
- [x] Made `BottomTerminalDrawer` and `RightPanel -> Terminal` mutually exclusive in `useUiStore`, keeping `TerminalPanel` unmounted when `RightPanel` is closed.
- [x] Eliminated `"Loading..."` flash, `RightPanel` double remount, and cached-thread IPC storms (`threadsGet`, `gitStatus`, `gitDiffSummary`, `gitCheckpointsList`, `orchestratorTasksList`, `providersInstancesList`), plus added a sequence guard and `clearThread` invalidation to `useGitStore.refresh`.
- [x] Added `threadId` onto `RunEventPayload` / `RunEventsPayload` from Rust (`AgentRuntime::thread_id_for_run`) and propagated early `threadId` hints through `runEvents.ts`, `runs.ts`, and `runHistoryCache.ts` before `registerRun`.
- [x] Removed the 12-thread pre-slice and subagent child threads from `buildCommands`, filtering all root threads first and capping displayed palette threads at 20.
- [x] Added `restoreSelectedInstanceId` so browsing old threads restores the remembered provider without triggering `providersWarmup`.
- [x] Verified with `pnpm.cmd typecheck && pnpm.cmd lint && pnpm.cmd test` (`bg-1796086154581-25`: 83 files, 640 passed, 14 skipped) and `cargo clippy --all-targets -- -D warnings && cargo test --lib && pnpm.cmd tauri build --no-bundle` (`bg-1796086122884-24`, exit 0).

## P2-4. God-file decomposition

- [x] Contract tests confirmed failing before split (`bg-1796086656961-26`, `bg-1796086657046-27`): `tests/p2-4-decomposition.test.tsx`, `p2_4_ipc_submodules_and_reexports_exist`, and `p2_4_runtime_submodules_exist_and_keep_contracts`.
- [x] Split `src-tauri/src/runtime/mod.rs` (5,448 → 1,516 lines) into `sandbox_fs.rs` (247 lines), `warmup.rs` (929 lines), `approvals.rs` (477 lines), `elicitations.rs` (212 lines), and `turn_loop.rs` (2,196 lines), preserving all public/test contracts and re-exports.
- [x] Split `src-tauri/src/ipc/mod.rs` (3,566 → 1,190 lines) into `ipc/threads.rs` (746 lines), `ipc/providers.rs` (589 lines), `ipc/git.rs` (436 lines), `ipc/mcp.rs` (219 lines), and `ipc/attachments.rs` (462 lines), preserving every IPC command name and Tauri registration in `lib.rs`.
- [x] Split `src/components/chat/MessagesTimeline.tsx` (2,143 → 1,134 lines) into `PlanCard.tsx` (88 lines), `ApprovalCard.tsx` (88 lines), `ActionGroupRow.tsx` (567 lines), and `TurnFooter.tsx` (291 lines), preserving re-exports and search-ignore attributes.
- [x] Split `src/components/chat/Composer.tsx` (1,564 → 1,394 lines) into `ComposerQueue.tsx` (167 lines), `ComposerMentionMenu.tsx` (56 lines), and `ComposerSlashMenu.tsx` (46 lines), preserving keyboard event precedence and exports.
- [x] Verified with `pnpm.cmd typecheck && pnpm.cmd lint && pnpm.cmd test` (`bg-1796087061658-28`: 84 files, 646 passed, 14 skipped) and `cargo clippy --all-targets -- -D warnings && cargo test --lib && pnpm.cmd tauri build --no-bundle` (`bg-1796088090906-29`, exit 0).

## P3-1. Bundle size & build optimizations

- [x] Regression test `tests/p3-1-bundle.test.ts` confirmed failure before fix (`bg-1796088624134-30`: entry chunk pulled `@xterm/xterm`).
- [x] Switched `TerminalPanel` import in `BottomTerminalDrawer.tsx` to `React.lazy` + `<Suspense fallback={null}>`, extracting `TerminalPanel` + `@xterm/xterm` into a separate 331 KB lazy chunk.
- [x] Switched `runEvents.ts` to statically import `loadThread` from `./threadLoad`, eliminating Vite's `INEFFECTIVE_DYNAMIC_IMPORT` warnings.
- [x] Compressed `src/assets/new-thread-bg.jpg` (1.72 MB) → `src/assets/new-thread-bg.webp` (1440×810, 152.4 KB) and updated `NewChatEmptyState.tsx`.
- [x] Added `katexWoff2Only()` in `vite.config.ts`, removing 40 redundant `.woff`/`.ttf` KaTeX font files from `dist/assets/` while keeping all `.woff2` fonts.
- [x] Verified with `pnpm.cmd typecheck && pnpm.cmd lint && pnpm.cmd test` (`bg-1796088752174-31`: 85 files, 647 passed, 14 skipped) and `pnpm.cmd tauri build --no-bundle`.

## P3-2. Sandboxed plugin runtime

- [x] Confirmed P3-2 regression tests failing before implementation (`bg-1796089156339-33`, `bg-1796089156517-34`, `bg-1796089705283-37`): `tests/p3-2-plugin-sandbox.test.tsx`, `p3_2_plugin_sandbox_api_exists`, `p3_2_plugins_read_entry_*`, `CommandPalette` plugin command execution, and `notify` action handling.
- [x] Implemented confined entry loader and output validator in `src-tauri/src/plugins/mod.rs`: extended `PluginInfo` with `commandDefs` / `slotDefs` (preserving legacy string entries), added `read_sandboxed_entry_in` (`.js`/`.mjs` confinement, UNC/root/traversal rejection, symlink escape check, size cap), added `validate_sandbox_output`, and registered `plugins_read_entry` in `src-tauri/src/lib.rs`.
- [x] Built null-origin sandbox runtime in `src/lib/pluginSandbox.ts` (strict CSP, nonce-bound `postMessage`, hidden `sandbox="allow-scripts"` iframe without `allow-same-origin`, timeout cleanup, allow-listed `notify`/`insertDraft` actions), `PluginSlotHost.tsx` mounted in `ChatHeader.tsx`, and `CommandPalette.tsx` / `src/lib/commands.ts` plugin command execution.
- [x] Verified with `pnpm.cmd typecheck && pnpm.cmd lint && pnpm.cmd test` (`bg-1796090113182-38`: 86 files, 652 passed, 14 skipped) and Rust Clippy / tests / `pnpm.cmd tauri build --no-bundle` (`bg-1796090180292-39`).

## P3-3. Cross-platform CI, Unix process groups & portable Node

- [x] Confirmed P3-3 regression tests failing before implementation (`bg-1796090659939-40`): `p3_3_node_archive_specs_cover_windows_macos_and_linux_targets`, `p3_3_managed_binary_paths_use_bin_dir_on_unix`, `p3_3_extract_node_tar_gz_strips_top_folder_rejects_traversal_and_handles_symlinks`, `p3_3_unix_kill_group_args_targets_negative_pgid`, and `p3_3_ci_workflow_runs_rust_tests_on_linux_macos_windows_with_node`.
- [x] Updated `.github/workflows/ci.yml` to run both `rust` (Clippy `-D warnings`) and `rust-test` (`cargo test --lib`) across `[ubuntu-latest, macos-latest, windows-latest]` (`fail-fast: false`), installing Linux WebKit/GTK system deps conditionally and provisioning Node 24 in `rust-test`.
- [x] Added `flate2` + `tar` in `src-tauri/Cargo.toml` and enabled portable Node v24.22.3 download/verification/activation for macOS (`darwin-arm64`/`darwin-x64`) and Linux (`linux-arm64`/`linux-x64`) in `src-tauri/src/toolchain.rs`, including safe `.tar.gz` extraction (traversal rejection, Unix permissions, confined symlinks) and `bin/` binary resolution in `managed_toolchain`.
- [x] Added Unix process-group creation (`process_group(0)`) and group termination (`kill -KILL/-TERM -- -{pid}`) across `drivers/acp.rs`, `drivers/pi_rpc.rs`, `mcp/stdio.rs`, `processes/mod.rs` (with PID fallback), and `runtime/background.rs`.
- [x] Gated hardcoded Windows `cmd` / ConPTY CPR handshakes in `runtime/terminals.rs` and `runtime/ptys.rs` tests so the suite passes on macOS and Linux as well as Windows.
- [x] Verified with `pnpm.cmd typecheck && pnpm.cmd lint && pnpm.cmd test` (`bg-1796091035437-42`: 86 files, 652 passed, 14 skipped) and `cargo clippy --all-targets -- -D warnings && cargo test --lib && pnpm.cmd tauri build --no-bundle` (`bg-1796091036042-43`, exit 0).
### Подготовка следующих пунктов

- P0-4. `browser::resolve_local` выбирает корень, у SVG два места записи заголовков для GET и HEAD. Сохранить привязку относительных ресурсов и сравнивать канонические формы Windows. Для теста есть локальный помощник `StaticServer`.
- P0-5. Общий `split_secrets` обрабатывает и stdio env, и HTTP/SSE заголовки. Хранилище и UI уже поддерживают ключ с пустым значением, тест явного секрета существует.
- P0-6. ACP получает `SpawnConfig.cwd` из рантайма. Регрессия может использовать существующий Node-мок из уникального каталога по имени файла. Проверить относительный `PULT_MOCK_AGENT`.
- P0-7. Есть индекс SQLite по `(run_id, seq)` и тест лимита. Проверить хронологию финальных дельт и границы Unicode. В `engine.rs` есть сторонние незакоммиченные правки.
- P0-8. Тест действия Branch уже мокает создание треда. Проверить сохранность исходного черновика и запись нового. `ProjectInfoWidget` отдельно использует глобальный prefill для команды и фокуса.
- P1-1. Открывать читателей после миграций. Для in-memory сохранить одно соединение. Сохранить согласованный снимок двух запросов `usage_report`; `next_seq` и смешанные транзакции остаются на записи.
- P1-2. Предикат и сортировка частичного индекса должны совпасть с запросом usage, который выбирает последний валидный снимок по порядку seq. При замене индекса тредов проверить запрос сортировки. `queuedCount` должен считать только незахваченные строки.
- P1-3. Использовать транзакцию завершения run и существующие правила coalesce. Проверить дедупликацию частично применённых живых дельт. Для истории изображений сохранить чтение старого base64 и повтор отправки, учесть разницу лимитов вложений.
- P1-4. При смене источника diff сохранять счётчики, статусы и `patchHash` даже для изменений той же длины. Резервные refs восстановления и чужие треды могут жить в том же репозитории. Чистить только refs с подтверждённым владельцем.
- P1-5. На исходной группировке 100 проектов и 3000 тредов дают 303 000 чтений `projectId`. Закрепить линейный проход, ограничение числа DOM-строк и сохранность фокуса переименования. Индекс ожидающих тредов обновлять при изменениях затронутых запусков, включая регистрацию, гидратацию и удаление. Обрезка Composer проверяется отдельно.
- P1-6. Исходная фикстура с 10 000 событиями инструментов проходит 25 000 000 строк при поиске tool call. При 2000 одиночных батчах копируется 1 999 000 ID событий. Закрепить обе проверки без порога по времени. Вытеснение транскрипта отделить от удаления данных треда. Сохранить связь runId с тредом для Git-обновлений и уведомлений. Активные взаимодействия и ожидание из P1-5 должны защищать от вытеснения.
- P2-1. Разделить жизненный цикл ACP-терминалов и ConPTY. Нативный тест PTY на Windows прошёл и закрепляет совместимость: после выхода обе записи остаются в списке, а запись в завершивший сеанс даёт `terminal.input_closed`. Хранить такую метаинформацию без хендлов. Доставлять последние байты перед выходом и учесть выход короткого процесса до ответа IPC. В stdio флаг скрытого окна уже стоит при запуске сервера, его не хватает у `taskkill`. Остановку шлюза ограничить жизненным циклом, per-server lock остаётся задачей P2-2.
- P2-2. Переносить авторизацию и запись в одном упорядоченном блоке. Сохранить проверки P0-2/P0-3. Ограничить чтение stderr до накопления строки. При блокировках MCP по серверу сохранить проверку поколения и дедупликацию. Проверить смену конфигурации во время прогрева.
- P2-3. Игнорировать таймеры и спиннеры в observer, сохранять один xterm при переключении панелей. Связать навигацию и Git-обновления с контрактом кэша P1-6. Для ранних событий покрыть побочные эффекты по threadId. Развести явный выбор провайдера и восстановление выбора.
- P2-4. Выносить самостоятельные IPC-модули и карточки первыми. Сохранить имена IPC, точки регистрации Tauri, порядок turn loop и приоритет клавиатурных событий Composer.
- P3-1. Проверять реальный вынос xterm после P2-3, визуальное соответствие фона и отсутствие старых форматов шрифтов KaTeX в артефактах.
- P3-2. Текущий манифест декларативный и выключен по умолчанию. Сохранять совместимость строковых записей и отделять ограниченные данные слотов и команд от IPC, сети, shell и файловой системы приложения.
- P3-3. Фикстурам Rust нужен Node в каждом CI job. Использовать текущую цепочку проверки хэша и атомарной активации Node, проверить Unix-пути и процессы на нативных runner.
