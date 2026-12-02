# Redaction 固定驗收清單（auth header／Bearer）

> 範圍：`crates/agentdock-core/src/redact.rs` 對 `Authorization`、`Cookie` 這類憑證的遮蔽。契約依據是 `docs/contracts/events.md` 的 "Redaction"（`Authorization`／cookie header 不得儲存）。
> 這份清單是**固定的**：reviewer 的 blocking 只能依本清單判定，清單外的寫法一律列為建議（follow-up），不退回 PR。要擴充清單，需要新開一個 PR 修改本文件並同步新增測試，且 `REDACTION_POLICY_VERSION` 只能變嚴格。
> 測試：`crates/agentdock-core/tests/redact_acceptance.rs`（每一項一個測試，名稱與編號對應）。假值一律是 `FAKEVAL9`。

Redaction 是盡力而為的 pattern 比對，不是完整的機密偵測；UI 與文件不得宣稱「已移除所有機密」。

## A. 要遮的名稱

不分大小寫，包括 `HTTP_` 前綴與 `-`、`_` 變體（`Proxy-Authorization`、`Proxy_Authorization`、`HTTP_PROXY_AUTHORIZATION`、`Http-Cookie` 都算）。

- `Authorization`、`Proxy-Authorization`、`Cookie`、`Set-Cookie`
- 獨立出現的 `Bearer <token>`（字元集 `[A-Za-z0-9._~+/=-]`；至少 8 個字元，這樣 `the bearer of bad news` 這類一般英文不會被誤遮。token 結尾是「邊界加 `bearer`」且後面還有空白與另一個 token 時，遮蔽範圍延伸過去，例如 `Bearer x/Bearer SECRET`）

名稱前面必須是邊界：行首、非單字字元，或字面的跳脫序列 `\n`／`\r`／`\t`。`xAuthorization:` 是另一個名稱，不遮。

測試：`a_names_in_every_case_and_separator_variant_text_and_json_key`、`a_standalone_bearer_token`。

## B. 要遮的寫法

| # | 寫法 | 測試 |
| --- | --- | --- |
| 1 | curl `-H "Name: value"`／`--header` | `b01_curl_header_arguments` |
| 2 | HTTP 原始請求（真的 CRLF），以及字面跳脫的 `\r\n`、`\n`、`\t` 緊接名稱或 `Bearer` | `b02_http_raw_request_real_and_literal_escapes` |
| 3 | curl `-v` 的 `>`、`<` 行 | `b03_curl_verbose_lines` |
| 4 | YAML 單行值、TOML `=`、logfmt、`Name=value` | `b04_yaml_toml_logfmt_and_name_equals_value` |
| 5 | Go 的 `map[Authorization:[…]]` | `b05_go_map_formatting` |
| 6 | Python tuple 與 JS entries 的文字形式，例如 `[('Authorization', '…')]` | `b06_python_tuple_and_js_entries_text` |
| 7 | PHP／Ruby 的 `=>`，值可以是字串或陣列（含跨行：`'Cookie' => [` 換行 `'…',` 換行 `]`） | `b07_php_and_ruby_fat_arrow`、`r6_b3_fat_arrow_with_array_values_including_multiline` |
| 8 | PowerShell 的 `$env:HTTP_AUTHORIZATION` | `b08_powershell_env` |
| 9 | JSON key，包括多層跳脫（`\"`、`\\\"`、…），以及值以空白或跳脫引號開頭 | `b09_json_key_text_with_nested_escapes_and_odd_value_starts` |
| 10 | JSON key 下的值是陣列或物件；Cookie 陣列有多個（含巢狀、跨行）元素時每個元素都要遮；同一行有兩個 header、第二個是元素含 `]` 的跨行陣列也要遮 | `b10_arrays_and_objects_under_a_header_key_every_element`、`r6_b1_second_header_array_on_the_same_line_keeps_tracking_its_strings`、`r7_junk_between_two_headers_on_one_line_never_hides_the_second_array`；物件值跨行也要遮 |
| 11 | JSON 樹中的 `{name, value}` 與 `[name, value]`（`redact_json`） | `b11_name_value_object_and_pair_array_in_the_json_tree` |

header 值的結尾由結構化掃描器（`replace_headers`／`header_value_end`／`scan_structured`）決定，regex 只負責找 header 名稱與分隔符。一般值遮到行尾；值以反斜線加 `[` 開頭（`Cookie: \[x …`）是一般值（`r6_b2_value_starting_with_backslash_and_bracket_is_redacted`）。值以 `[` 或 `{` 開頭時是結構化值：單趟線性掃描，數括號深度（引號內不算，引號前的反斜線奇數個才是跳脫；同時以「忽略跳脫」再掃一次；字串元素含真換行時，另有「換行不重設引號」的模式，共四種模式取最遠的結尾，共用同一個工作量上限，所以多層跳脫的 JSON 文字與 `'a<LF>]'` 也成立，測試 `r8_string_elements_with_a_real_line_break_do_not_end_the_array`；一般值的掃描也計入上限，`r8_many_plain_headers_on_one_line_are_linear`），配對關閉後該行其餘部分一律當一般文字（不再解析引號），仍未關閉時換行繼續遮，沒有關閉就到文字結尾。值之中又出現的 header（同行第二個 header，中間夾任何雜訊）各自算出結尾，取聯集的最遠者，所以不會留下半截可見。掃描有總工作量上限（文字長度的 16 倍加 4096），用盡就遮到文字結尾（多遮不少遮）。`=>` 與 `:`／`=` 同屬分隔符，保留在輸出中，第二趟不再變動（`r7_fat_arrow_converges_in_two_passes_and_keeps_the_separator`）；物件值可跨行（`r7_object_value_is_redacted_through_its_closing_brace_over_lines`），輸出格式為「名稱 分隔符 標記」（`r7_output_format_is_name_separator_marker`），大量未關閉 header 維持線性（`r7_many_open_headers_stay_linear`）。known secret 與 private key 先換成不以 `[` 開頭的暫存字元，最後才換回 `[REDACTED:...]`，所以值以它們開頭時，其餘部分照樣被遮。key 或 `name` 不分大小寫等於 A 的名稱、且值不是 null／bool／數字時，整個值（字串、陣列、物件）換成 `"[REDACTED:auth_header]"`，key 與 `name` 保留。

## C. 不變式

1. 上述任何寫法，假值都不能出現在輸出中。測試：B 的各項測試、`r4_b1_*`／`r4_b2_*`／`r4_b3_*`（第 4 輪 review 的重現輸入），加上 `c_fuzz_header_spellings_never_leak_in_any_context_over_100k_strings`（fuzz 的前綴雜訊刻意排除含 `BEGIN` 的片段：它會和寫法裡的 `END` 配成一個 private key 區塊，吃掉那個寫法自己的 header 名稱，這是 private key 規則本身的行為，不是漏遮；100,000 筆：隨機前後文＋約 30 種寫法＋值的變化：以 known secret 或 private key 開頭、含 `]`、以 `[` 開頭、token 內含 `Bearer`、多層巢狀陣列）。
2. 任何輸入的輸出長度都不超過 65,536 字元（含截斷標記）。測試：`c_output_never_exceeds_the_limit_for_hostile_long_inputs`，以及 fuzz 測試內的長度斷言。
3. 任何輸入都滿足 `redact(redact(x)) == redact(x)`，且重 redact 不再回報任何規則。測試：
   - `c_fuzz_idempotent_and_bounded_over_200k_short_strings`（200,000 筆短字串，片語包含家目錄、Bearer、引號、跳脫、標記、多位元組）
   - `c_fuzz_json_trees_are_idempotent`（20,000 棵 JSON 樹）
   - `c_home_path_and_bearer_combinations_are_stable`（家目錄與 Bearer 組合）
   - `r4_b4_known_secret_that_is_part_of_a_marker_converges`（known secret 是標記的子字串；比對時略過與本模組標記重疊的命中）
   - `r4_rerunning_redact_json_and_home_tilde_report_no_rules`（重跑 `redact_json`、home 設為 `~` 都不再回報規則）
   - `c_concatenated_home_paths_converge_in_few_passes_for_any_length`（家目錄串接 2、3、12、50、400 次）
4. 收斂不能依賴固定輪數上限：每條規則在單趟內就要冪等（家目錄規則不消耗前後字元），`redact_text` 回傳整條流程的不動點，`MAX_STABILIZE_PASSES`（64）只是限制工作量的保險絲。測試：`c_concatenated_home_paths_converge_in_few_passes_for_any_length` 斷言任何長度的串接都在 3 趟內收斂（`Redactor::redact_text_counting`）。

5. 截斷標記在重 redact 後仍在，輸出不變：header、token 等規則不會吞掉結尾的 `…[truncated N chars]`（`apply_rules` 先把它拆下來，最後接回）。截斷點也不會落在 `[REDACTED:...]` 標記中間（落在中間就退回標記開頭，標記上的 N 等於實際移除的字元數），所以重 redact 不回報任何規則。測試：`truncation_marker_survives_a_second_pass_and_the_output_is_unchanged`、`cut_never_lands_inside_a_marker_so_the_second_pass_is_a_no_op`（`redact_adversarial.rs`，pad 0..60 × 4 種模板）。

可用 `REDACT_FUZZ_SEED=<n>` 換種子做額外探索（預設種子固定，CI 結果可重現）。

## 凍結的驗收範圍（第 8 輪起）

必須遮蔽（清單內，漏遮才算 blocking）：
- 語法：JSON、Python repr（dict／list／tuple）、PHP／Ruby 陣列字面值、TOML 陣列。
- 字串形式：一般單引號、雙引號、三單引號（`'''`）、三雙引號（`"""`），含反斜線跳脫。三引號字串內的單一引號、`]`、`}`、換行都不改變字串狀態；結尾依 TOML：遇到連續 n 個相同引號（n ≥ 3）時，字串在這一整段的結尾結束，最後三個是結束符，前面 n−3 個是內容（`'''a''''` 的內容是 `a'`；n 超過 5 在 TOML 不合法，同樣處理）。測試：`triple_quoted_elements_with_inner_quote_and_bracket_do_not_end_the_value`（`redact_adversarial.rs`）、fuzz 的 `ARRAY_CONTENTS`。

**凍結清單外的外洩不算 blocking**，只記為建議；要擴充需另開 PR 修改本文件並同步新增測試。

## D. 清單外（只列為建議，不阻擋 PR）

- N3 一般（非 `[`／`{` 開頭）值跨行：仍只遮到行尾；結構化值（陣列、物件）已移到 B10。
- N3a 值從下一行才開始（例：Python tuple 值跨行 `('a',` 換行 `'FAKEVAL9')`、`[('Cookie',` 換行 `  'FAKEVAL9')]`、`"Cookie":` 換行 `["FAKEVAL9"]`）不保證遮蔽；多層跳脫的 JSON 中夾真換行也不保證。
- N3b 取捨：一般程式碼（`cookie => {` 區塊、`const cookie = {...}`）會被多遮，因為 `{` 開頭的值一律視為結構化值，沒關閉就遮到文字結尾。
- N3c 不保證（凍結範圍外的語法）：註解內含 `]`、JS template literal（反引號字串）、Ruby 字串插值（`#{...}`）、TOML 混合跳脫（literal 與 basic 字串的跳脫規則混用）、Go map 字面值，以及其他未列在凍結範圍的語法。
- N4 其他認證寫法：curl `--cookie`／`-b`、`-u`、URL userinfo（`https://user:pass@host`）、XML、Markdown 表格等。
- N5 known secret 區間收集的效能（`find_overlapping_iter` 在大量重疊命中時可能偏慢）。
- N6 debug 建置下的效能（時間預算測試在 debug 下較慢）。
- N7 Windows 家目錄規則沒有左邊界；`Regex` 建構失敗時靜默 `.ok()`（home 規則會被略過，沒有告警）。
- 非認證名稱的 MCP header（例如 `X-Api-Key`）與環境變數的值：由 P3-4／P3-5 負責不儲存（`events.md` 的 "Never stored"），`redact.rs` 不處理，也不從名稱猜測。
- 跳脫序列 `\u000a`、`\x0a` 這類（不是 `\n`、`\r`、`\t`）緊接名稱的寫法。
- JSON key 的長度上限（超長 key 目前不掃描也不改）。
- 其他機密形狀（JWT、Stripe、`password=` 等）：之後提高 `REDACTION_POLICY_VERSION` 時再加。
