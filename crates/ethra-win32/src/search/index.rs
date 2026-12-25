//! Local Windows Search. Run on the index worker, never on the UI or Alt+Tab thread.
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::{Duration, Instant};
use windows::core::{w, Result as WinResult, BSTR, GUID, PCWSTR};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, FILE_ATTRIBUTE_DIRECTORY};
use windows::Win32::System::Com::{
    CLSIDFromProgID, CoCreateInstance, CoInitializeEx, CoUninitialize, IDispatch,
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, DISPATCH_FLAGS, DISPATCH_METHOD,
    DISPATCH_PROPERTYGET, DISPATCH_PROPERTYPUT, DISPPARAMS,
};
use windows::Win32::System::Ole::DISPID_PROPERTYPUT;
use windows::Win32::System::Variant::VARIANT;

const LIMIT: usize = 30;
const TIMEOUT: i32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IndexedItem {
    pub path: PathBuf,
    pub is_dir: bool,
}

fn statement(query: &str) -> Option<String> {
    let query = query.trim();
    if !(2..=255).contains(&query.chars().count()) || query.chars().any(char::is_control) {
        return None;
    }
    // Windows Search SQL uses bracket escapes for LIKE metacharacters.
    let mut sql = format!(
        "SELECT TOP {LIMIT} System.ItemPathDisplay, System.FileAttributes \
                           FROM SYSTEMINDEX WHERE SCOPE='file:'"
    );
    for term in query.split_whitespace() {
        sql.push_str(" AND System.FileName LIKE '%");
        for ch in term.chars() {
            match ch {
                '\'' => sql.push_str("''"),
                '[' => sql.push_str("[[]"),
                '%' => sql.push_str("[%]"),
                '_' => sql.push_str("[_]"),
                ch => sql.push(ch),
            }
        }
        sql.push_str("%'");
    }
    sql.push_str(" ORDER BY System.DateModified DESC");
    Some(sql)
}

fn local(path: &Path) -> bool {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return false;
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        return false;
    };
    if parts.next() != Some(Component::RootDir) || path.file_name().is_none() {
        return false;
    }
    if !parts.all(|part| match part {
        Component::Normal(name) => !name.to_string_lossy().contains([':', '\0']),
        _ => false,
    }) {
        return false;
    }
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // DRIVE_REMOVABLE or DRIVE_FIXED. A drive letter can be a mapped network share.
    matches!(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }, 2 | 3)
}

pub fn open(item: &IndexedItem) -> Result<(), String> {
    if !local(&item.path)
        || !item.path.metadata().is_ok_and(|info| {
            if item.is_dir {
                info.is_dir()
            } else {
                info.is_file()
            }
        })
    {
        return Err("Indexed item unavailable".into());
    }
    super::shell_open(item.path.as_os_str())
}

/// Missing/disabled Search or a provider timeout leaves the other sources intact.
pub fn query(text: &str) -> Vec<IndexedItem> {
    query_with(text, run)
}

fn query_with(
    text: &str,
    provider: impl FnOnce(&str) -> WinResult<Vec<IndexedItem>>,
) -> Vec<IndexedItem> {
    let Some(sql) = statement(text) else {
        return Vec::new();
    };
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return Vec::new();
    }
    let result = provider(&sql).unwrap_or_default();
    // All dispatch objects and variants are dropped inside run before COM teardown.
    unsafe { CoUninitialize() };
    result
}

fn run(sql: &str) -> WinResult<Vec<IndexedItem>> {
    let db: IDispatch = unsafe {
        CoCreateInstance(
            &CLSIDFromProgID(w!("ADODB.Connection"))?,
            None,
            CLSCTX_INPROC_SERVER,
        )?
    };
    let mut timeout = [VARIANT::from(TIMEOUT)];
    invoke(
        &db,
        w!("ConnectionTimeout"),
        DISPATCH_PROPERTYPUT,
        &mut timeout,
    )?;
    invoke(
        &db,
        w!("CommandTimeout"),
        DISPATCH_PROPERTYPUT,
        &mut timeout,
    )?;
    let connection = "Provider=Search.CollatorDSO.1;Extended Properties='Application=Windows';";
    invoke(&db, w!("Open"), DISPATCH_METHOD, &mut [connection.into()])?;
    let result = read_rows(&db, sql);
    let _ = invoke(&db, w!("Close"), DISPATCH_METHOD, &mut []);
    result
}

fn read_rows(db: &IDispatch, sql: &str) -> WinResult<Vec<IndexedItem>> {
    let start = Instant::now();
    let rows = IDispatch::try_from(&invoke(
        db,
        w!("Execute"),
        DISPATCH_METHOD,
        &mut [sql.into()],
    )?)?;
    let fields = IDispatch::try_from(&get(&rows, w!("Fields"))?)?;
    let field = |i: i32| {
        IDispatch::try_from(&invoke(
            &fields,
            w!("Item"),
            DISPATCH_PROPERTYGET,
            &mut [i.into()],
        )?)
    };
    let name = field(0)?;
    let attributes = field(1)?;
    let mut items = Vec::new();
    for _ in 0..LIMIT {
        if start.elapsed() >= Duration::from_secs(TIMEOUT as u64)
            || bool::try_from(&get(&rows, w!("EOF"))?)?
        {
            break;
        }
        if let (Ok(raw), Ok(flags)) = (
            BSTR::try_from(&get(&name, w!("Value"))?),
            u32::try_from(&get(&attributes, w!("Value"))?),
        ) {
            let path = PathBuf::from(OsString::from_wide(&raw));
            if local(&path) {
                items.push(IndexedItem {
                    path,
                    is_dir: flags & FILE_ATTRIBUTE_DIRECTORY.0 != 0,
                });
            }
        }
        if invoke(&rows, w!("MoveNext"), DISPATCH_METHOD, &mut []).is_err() {
            break;
        }
    }
    Ok(items)
}

fn get(object: &IDispatch, name: PCWSTR) -> WinResult<VARIANT> {
    invoke(object, name, DISPATCH_PROPERTYGET, &mut [])
}

// ADO Automation calls below accept at most one argument. The windows crate owns
// returned VARIANTs and IDispatch references, including on early error returns.
fn invoke(
    object: &IDispatch,
    name: PCWSTR,
    flags: DISPATCH_FLAGS,
    args: &mut [VARIANT],
) -> WinResult<VARIANT> {
    let mut id = 0;
    let mut put = DISPID_PROPERTYPUT;
    let mut params = DISPPARAMS::default();
    if !args.is_empty() {
        params.rgvarg = args.as_mut_ptr();
        params.cArgs = args.len() as u32;
    }
    if flags == DISPATCH_PROPERTYPUT {
        params.rgdispidNamedArgs = &mut put;
        params.cNamedArgs = 1;
    }
    let mut result = VARIANT::default();
    unsafe {
        object.GetIDsOfNames(&GUID::zeroed(), &name, 1, 0, &mut id)?;
        object.Invoke(
            id,
            &GUID::zeroed(),
            0,
            flags,
            &params,
            Some(&mut result),
            None,
            None,
        )?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_is_bounded_and_treats_input_as_literal_terms() {
        for q in ["", " a ", "界", "hi\0there", &"a".repeat(256)] {
            assert!(statement(q).is_none());
        }
        let sql = statement("o'brien 50%_[").unwrap();
        assert!(sql.starts_with("SELECT TOP 30 "));
        assert!(sql.contains("LIKE '%o''brien%' AND System.FileName LIKE '%50[%][_][[]%'"));
    }

    #[test]
    fn disabled_provider_returns_empty_results() {
        assert!(query_with("test", |_| Err(windows::Win32::Foundation::E_FAIL.into())).is_empty());
        assert!(query_with("x", |_| panic!("should not query a single character")).is_empty());
    }

    #[test]
    fn rejects_nonlocal_or_invalid_paths() {
        for path in [
            r"relative.txt",
            r"\\server\files\a",
            r"C:\..\secret",
            r"C:\name:stream",
            "ms-settings:display",
            r"\\?\C:\file",
        ] {
            assert!(!local(Path::new(path)));
        }
    }

    #[test]
    #[ignore = "requires Windows Search and an indexed item matching ETHRA_INDEX_PROBE"]
    fn live_index() {
        let query_text = std::env::var("ETHRA_INDEX_PROBE").expect("set ETHRA_INDEX_PROBE");
        let results = query(&query_text);
        assert!((1..=LIMIT).contains(&results.len()));
        assert!(results.iter().all(|item| local(&item.path)));
        assert!(results.iter().any(|item| item
            .path
            .metadata()
            .is_ok_and(|info| info.is_dir() == item.is_dir)));
    }
}
