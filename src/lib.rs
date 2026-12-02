//! zui_translator —— 把 translator-rs 包成最普通的 C 接口。
//!
//! 约定：
//! * 所有字符串都是 UTF-8、以 \0 结尾。
//! * 返回 *mut c_char 的函数，返回的是 JSON：{"ok":true,"data":...} 或 {"ok":false,"error":"..."}，
//!   调用方用完必须调用 zt_free_string 释放。
//! * 文字识别（zt_ocr_recognize）只在编译时带了 --features ocr 才存在。
//! * 下载由宿主（C#）自己做：zt_install_begin 给出每个文件的下载地址和落地路径，
//!   宿主下载好后逐个调用 zt_install_done，最后 zt_install_commit。

use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Mutex;

use serde_json::{json, Value};
use translator::language_detect::detect_language;
use translator::{
    DownloadEncoding, DownloadTask, Feature, FsPackInstallChecker, Installation, LanguageCode,
    StageTarget, TranslatorSession,
};

static LAST_ERROR: Mutex<String> = Mutex::new(String::new());

fn set_error(msg: impl ToString) {
    if let Ok(mut g) = LAST_ERROR.lock() {
        *g = msg.to_string();
    }
}

fn cstr<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

fn into_c(s: String) -> *mut c_char {
    CString::new(s.replace('\0', ""))
        .map(CString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

fn reply(v: Value) -> *mut c_char {
    into_c(v.to_string())
}

fn ok(data: Value) -> *mut c_char {
    reply(json!({ "ok": true, "data": data }))
}

fn fail(msg: impl ToString) -> *mut c_char {
    reply(json!({ "ok": false, "error": msg.to_string() }))
}

fn guard<F: FnOnce() -> *mut c_char>(f: F) -> *mut c_char {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| fail("内部错误（panic）"))
}

fn session<'a>(h: *mut TranslatorSession) -> Option<&'a TranslatorSession> {
    unsafe { h.as_ref() }
}

fn feature(n: i32) -> Option<Feature> {
    match n {
        0 => Some(Feature::Core),
        1 => Some(Feature::Dictionary),
        2 => Some(Feature::Tts),
        _ => None,
    }
}

// ---------------------------------------------------------------- 生命周期

/// 打开翻译会话。失败返回 NULL，原因用 zt_last_error 取。
/// bundled_json：随软件带的语言目录（安卓应用里的 index_v7.json）；
/// disk_json：可选，比内置更新的目录；base_dir：语言包安装目录。
#[no_mangle]
pub extern "C" fn zt_open(
    bundled_json: *const c_char,
    disk_json: *const c_char,
    base_dir: *const c_char,
) -> *mut TranslatorSession {
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<TranslatorSession, String> {
        let bundled = cstr(bundled_json).ok_or("缺少内置语言目录")?;
        let base = cstr(base_dir).ok_or("缺少数据目录")?.to_string();
        let checker = FsPackInstallChecker::new(&base[..]);
        TranslatorSession::open(bundled, cstr(disk_json), base.clone(), &checker)
            .map_err(|e| e.message)
    }));
    match result {
        Ok(Ok(s)) => Box::into_raw(Box::new(s)),
        Ok(Err(e)) => {
            set_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_error("内部错误（panic）");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub extern "C" fn zt_close(h: *mut TranslatorSession) {
    if !h.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe { drop(Box::from_raw(h)) }));
    }
}

#[no_mangle]
pub extern "C" fn zt_free_string(p: *mut c_char) {
    if !p.is_null() {
        unsafe { drop(CString::from_raw(p)) }
    }
}

#[no_mangle]
pub extern "C" fn zt_last_error() -> *mut c_char {
    let msg = LAST_ERROR.lock().map(|g| g.clone()).unwrap_or_default();
    into_c(msg)
}

#[no_mangle]
pub extern "C" fn zt_version() -> *mut c_char {
    into_c(env!("CARGO_PKG_VERSION").to_string())
}

// ---------------------------------------------------------------- 翻译

/// 语言列表：每种语言的名称、是否有核心包/词典、体积、是否已安装。
#[no_mangle]
pub extern "C" fn zt_languages(h: *mut TranslatorSession) -> *mut c_char {
    guard(|| {
        let Some(s) = session(h) else { return fail("无效句柄") };
        let rows: Vec<Value> = s
            .language_overview()
            .into_iter()
            .map(|o| {
                json!({
                    "code": o.language.code,
                    "name": o.language.display_name,
                    "short_name": o.language.short_display_name,
                    "from_english": o.availability.has_from_english,
                    "to_english": o.availability.has_to_english,
                    "core_size": o.core_size_bytes,
                    "core_installed": o.core_installed,
                    "dict_size": o.dictionary_size_bytes,
                    "dict_installed": o.dictionary_installed,
                    "tts_size": o.tts_size_bytes,
                })
            })
            .collect();
        ok(Value::Array(rows))
    })
}

#[no_mangle]
pub extern "C" fn zt_translate(
    h: *mut TranslatorSession,
    from: *const c_char,
    to: *const c_char,
    text: *const c_char,
) -> *mut c_char {
    guard(|| {
        let (Some(s), Some(f), Some(t), Some(x)) =
            (session(h), cstr(from), cstr(to), cstr(text))
        else {
            return fail("参数无效");
        };
        match s.translate_text(f, t, x) {
            Ok(r) => ok(json!(r)),
            Err(e) => fail(e.message),
        }
    })
}

/// fragments_json：字符串数组（每项是一段 HTML 片段），返回同样长度的译文数组。
#[no_mangle]
pub extern "C" fn zt_translate_html(
    h: *mut TranslatorSession,
    from: *const c_char,
    to: *const c_char,
    fragments_json: *const c_char,
) -> *mut c_char {
    guard(|| {
        let (Some(s), Some(f), Some(t), Some(j)) =
            (session(h), cstr(from), cstr(to), cstr(fragments_json))
        else {
            return fail("参数无效");
        };
        let frags: Vec<String> = match serde_json::from_str(j) {
            Ok(v) => v,
            Err(e) => return fail(e),
        };
        match s.translate_html_fragments(f, t, &frags) {
            Ok(r) => ok(json!(r)),
            Err(e) => fail(e.message),
        }
    })
}

/// 检测语言。hint 可为 NULL 或空串。检测不出时 data 为 null。
#[no_mangle]
pub extern "C" fn zt_detect(text: *const c_char, hint: *const c_char) -> *mut c_char {
    guard(|| {
        let Some(x) = cstr(text) else { return fail("参数无效") };
        let hint = cstr(hint).filter(|h| !h.is_empty()).map(LanguageCode::from);
        match detect_language(x, hint.as_ref()) {
            Some(d) => ok(json!({
                "language": d.language,
                "reliable": d.is_reliable,
                "confidence": d.confidence,
            })),
            None => ok(Value::Null),
        }
    })
}

#[no_mangle]
pub extern "C" fn zt_cancel(h: *mut TranslatorSession) {
    if let Some(s) = session(h) {
        s.cancel_ongoing_work();
    }
}

// ---------------------------------------------------------------- 语言包安装 / 删除

pub struct InstallHandle {
    inst: Installation,
    tasks: Vec<DownloadTask>,
}

/// feature_id：0=翻译核心包，1=词典，2=朗读。
/// 成功时 *out_install 得到安装句柄，data 里是 {total_size, tasks:[...]}。
#[no_mangle]
pub extern "C" fn zt_install_begin(
    h: *mut TranslatorSession,
    lang: *const c_char,
    feature_id: i32,
    out_install: *mut *mut InstallHandle,
) -> *mut c_char {
    guard(|| {
        if out_install.is_null() {
            return fail("参数无效");
        }
        unsafe { *out_install = std::ptr::null_mut() };
        let (Some(s), Some(code)) = (session(h), cstr(lang)) else {
            return fail("参数无效");
        };
        let Some(feat) = feature(feature_id) else {
            return fail("未知的功能类型");
        };
        let Some(plan) = s.plan_download(code, feat, None) else {
            return fail("没有需要安装的内容");
        };
        let total = plan.total_size;
        let tasks = plan.tasks.clone();
        let inst = match s.begin_install(plan) {
            Ok(i) => i,
            Err(e) => return fail(e),
        };
        let mut list = Vec::new();
        for (i, t) in tasks.iter().enumerate() {
            let target = match inst.stage_target(t) {
                Ok(x) => x,
                Err(e) => return fail(e),
            };
            let mut item = json!({
                "index": i,
                "pack_id": t.pack_id,
                "url": t.url,
                "size_bytes": t.size_bytes,
            });
            match target {
                StageTarget::File { path, encoding } => {
                    item["kind"] = json!("file");
                    item["path"] = json!(path);
                    item["encoding"] = json!(match encoding {
                        DownloadEncoding::Identity => "identity",
                        DownloadEncoding::Gzip => "gzip",
                    });
                }
                StageTarget::Zip { archive_path, unpack_dir } => {
                    item["kind"] = json!("zip");
                    item["path"] = json!(archive_path);
                    item["unpack_dir"] = json!(unpack_dir);
                }
            }
            list.push(item);
        }
        unsafe { *out_install = Box::into_raw(Box::new(InstallHandle { inst, tasks })) };
        ok(json!({ "total_size": total, "tasks": list }))
    })
}

/// 宿主把第 index 个任务下载并放好之后调用。
#[no_mangle]
pub extern "C" fn zt_install_done(inst: *mut InstallHandle, index: i32) -> *mut c_char {
    guard(|| {
        let Some(i) = (unsafe { inst.as_ref() }) else {
            return fail("无效的安装句柄");
        };
        let Some(task) = usize::try_from(index).ok().and_then(|n| i.tasks.get(n)) else {
            return fail("任务序号无效");
        };
        match i.inst.mark_staged(task) {
            Ok(()) => ok(Value::Null),
            Err(e) => fail(e),
        }
    })
}

/// 全部任务完成后提交：文件一起移动到位，之后才算"已安装"。
#[no_mangle]
pub extern "C" fn zt_install_commit(
    h: *mut TranslatorSession,
    inst: *mut InstallHandle,
) -> *mut c_char {
    guard(|| {
        let (Some(s), Some(i)) = (session(h), unsafe { inst.as_ref() }) else {
            return fail("参数无效");
        };
        match s.commit_install(&i.inst) {
            Ok(()) => ok(Value::Null),
            Err(e) => fail(e),
        }
    })
}

#[no_mangle]
pub extern "C" fn zt_install_free(inst: *mut InstallHandle) {
    if !inst.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe { drop(Box::from_raw(inst)) }));
    }
}

/// 清理上次中断留下的临时下载目录。
#[no_mangle]
pub extern "C" fn zt_install_cleanup(h: *mut TranslatorSession) -> *mut c_char {
    guard(|| {
        let Some(s) = session(h) else { return fail("无效句柄") };
        match s.discard_abandoned_installs() {
            Ok(()) => ok(Value::Null),
            Err(e) => fail(e),
        }
    })
}

#[no_mangle]
pub extern "C" fn zt_delete(
    h: *mut TranslatorSession,
    lang: *const c_char,
    feature_id: i32,
) -> *mut c_char {
    guard(|| {
        let (Some(s), Some(code)) = (session(h), cstr(lang)) else {
            return fail("参数无效");
        };
        let Some(feat) = feature(feature_id) else {
            return fail("未知的功能类型");
        };
        let plan = s.prepare_delete(code, feat);
        s.apply_delete_plan(&plan);
        ok(Value::Null)
    })
}

// ---------------------------------------------------------------- 词典（需要 --features dictionary）

/// 查词。lang 是词所属的语言。找不到时 data 为 null。
/// tag：1=只有该语言自己的释义，2=只有英文释义，3=两者都有（entries[0] 是本语言，entries[1] 是英文）。
#[cfg(feature = "dictionary")]
#[no_mangle]
pub extern "C" fn zt_lookup(
    h: *mut TranslatorSession,
    lang: *const c_char,
    word: *const c_char,
) -> *mut c_char {
    guard(|| {
        let (Some(sess), Some(code), Some(w)) = (session(h), cstr(lang), cstr(word)) else {
            return fail("参数无效");
        };
        match sess.lookup_dictionary(code, w) {
            Ok(Some(e)) => {
                let entries: Vec<Value> = e
                    .entries
                    .iter()
                    .map(|en| {
                        let senses: Vec<Value> = en
                            .senses
                            .iter()
                            .map(|sn| {
                                let glosses: Vec<Vec<String>> =
                                    sn.glosses.iter().map(|g| g.gloss_lines.clone()).collect();
                                json!({ "pos": sn.pos.to_string(), "glosses": glosses })
                            })
                            .collect();
                        json!({ "senses": senses })
                    })
                    .collect();
                ok(json!({
                    "word": e.word,
                    "tag": e.tag as u8,
                    "sounds": e.sounds,
                    "hyphenations": e.hyphenations,
                    "redirects": e.redirects,
                    "entries": entries,
                }))
            }
            Ok(None) => ok(Value::Null),
            Err(e) => fail(e.message),
        }
    })
}

// ---------------------------------------------------------------- 文字识别（需要 --features ocr）

/// 识别一张图片里的文字。
///
/// rgba / rgba_len：图片像素，每个像素 4 个字节（R、G、B、A），按行从上到下排列，所以长度必须等于 width * height * 4。
/// source：图片里文字的语言代码；"auto" 或空串表示自动判断（需要装了对应的识别包）。
/// target：翻译成什么语言。引擎的识别流程会顺带翻译一遍，这里需要给一个已经能翻译到的目标语言；
///         调用方只取识别出的原文，不用译文（原文和目标语言相同时引擎不会翻译，原样返回）。
/// max_image_size：图片长边超过这个值会先缩小再识别（安卓版默认 1400）。
/// min_confidence：0～100，低于这个把握的文字行丢掉（安卓版默认 75）。
///
/// 成功时 data 是 {"source_code":"识别出的语言","text":"全部文字（块与块之间用换行）",
///   "blocks":[{"text":"...","left":..,"top":..,"right":..,"bottom":..}]}。
/// 图里没有文字时返回失败，error 是 "No text found in image..."。
#[cfg(feature = "ocr")]
#[no_mangle]
pub extern "C" fn zt_ocr_recognize(
    h: *mut TranslatorSession,
    rgba: *const u8,
    rgba_len: usize,
    width: u32,
    height: u32,
    max_image_size: u32,
    source: *const c_char,
    target: *const c_char,
    min_confidence: u32,
) -> *mut c_char {
    use translator::ocr::OcrSourceSelection;
    use translator::settings::BackgroundMode;

    guard(|| {
        let (Some(s), Some(t)) = (session(h), cstr(target)) else {
            return fail("参数无效");
        };
        if rgba.is_null() || width == 0 || height == 0 {
            return fail("图片为空");
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4));
        if expected != Some(rgba_len) {
            return fail(format!(
                "图片像素长度不对：{width}x{height} 应为 {} 字节，实际 {rgba_len}",
                (width as u64) * (height as u64) * 4
            ));
        }
        let pixels = unsafe { std::slice::from_raw_parts(rgba, rgba_len) };

        let selection = match cstr(source).filter(|x| !x.is_empty() && *x != "auto") {
            Some(code) => OcrSourceSelection::specific(code),
            None => OcrSourceSelection::auto(),
        };

        match s.translate_image_rgba(
            pixels,
            width,
            height,
            max_image_size,
            selection,
            t,
            min_confidence,
            None,
            BackgroundMode::AutoDetect,
            None,
        ) {
            Ok(r) => {
                let blocks: Vec<Value> = r
                    .overlay
                    .blocks
                    .iter()
                    .map(|b| {
                        json!({
                            "text": b.source_text,
                            "left": b.bounding_box.left,
                            "top": b.bounding_box.top,
                            "right": b.bounding_box.right,
                            "bottom": b.bounding_box.bottom,
                        })
                    })
                    .collect();
                ok(json!({
                    "source_code": r.source_code.as_str(),
                    "text": r.overlay.extracted_text,
                    "blocks": blocks,
                }))
            }
            Err(e) => fail(e.message),
        }
    })
}
