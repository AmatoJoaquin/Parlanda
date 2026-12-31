//! Los links del chat. Los escribe otra persona: solo cuentan los de páginas web.

use crate::guard;
use anyhow::Result;
use std::thread;
use windows::{
    Win32::{
        System::{
            Com::{CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IDispatch},
            Variant::VARIANT,
        },
        UI::{
            Shell::{
                IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, IUnknown_QueryService,
                SID_STopLevelBrowser, SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellExecuteW,
                ShellWindows,
            },
            WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, SW_SHOWNORMAL},
        },
    },
    core::{HSTRING, Interface},
};

/// Parte un mensaje en trozos; los que son un link traen la dirección que abren.
pub fn split(text: &str) -> Vec<(&str, Option<String>)> {
    let mut parts = Vec::new();
    let mut done = 0;
    for (start, _) in text.char_indices() {
        if start < done {
            continue;
        }
        let Some((link, url)) = link_at(text, start) else { continue };
        if done < start {
            parts.push((&text[done..start], None));
        }
        parts.push((link, Some(url)));
        done = start + link.len();
    }
    if done < text.len() {
        parts.push((&text[done..], None));
    }
    parts
}

/// Abre en el navegador de siempre un link de `split`. En un hilo, para no frenar la ventana.
pub fn open(url: String) {
    thread::spawn(move || {
        if let Err(e) = ask_desktop(&url) {
            guard::log(&format!("link, sin el escritorio: {e:#}"));
            unsafe { ShellExecuteW(None, None, &HSTRING::from(url), None, None, SW_SHOWNORMAL) };
        }
    });
}

/// Abre las licencias de Parlanda y de lo que usa. Van dentro del `.exe`, que se reparte solo.
pub fn licences() -> Result<()> {
    let file = std::env::temp_dir().join("Parlanda - licencias.txt");
    std::fs::write(&file, include_str!("../LICENCIAS.txt"))?;
    unsafe { ShellExecuteW(None, None, &HSTRING::from(file.as_path()), None, None, SW_SHOWNORMAL) };
    Ok(())
}

/// Se lo pide al escritorio: un navegador abierto desde aquí sería parte de Parlanda, y su sonido quedaría
/// afuera al compartir todo el sonido. `explorer.exe "link"` haría lo mismo, pero corta a los 259 caracteres.
fn ask_desktop(url: &str) -> Result<()> {
    let none = VARIANT::default();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let desktop = windows.FindWindowSW(&none, &none, SWC_DESKTOP, &mut 0, SWFO_NEEDDISPATCH)?;
        let desktop: IShellBrowser = IUnknown_QueryService(&desktop, &SID_STopLevelBrowser)?;
        let view: IDispatch = desktop.QueryActiveShellView()?.GetItemObject(SVGIO_BACKGROUND)?;
        let shell: IShellDispatch2 = view.cast::<IShellFolderViewDual>()?.Application()?.cast()?;
        // Sin este permiso, el navegador podría abrirse detrás.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        shell.ShellExecute(&url.into(), &none, &none, &none, &none)?;
    }
    Ok(())
}

fn link_at(text: &str, start: usize) -> Option<(&str, String)> {
    if text[..start].ends_with(char::is_alphanumeric) {
        return None;
    }
    let rest = &text[start..];
    let starts = |head: &&str| rest.get(..head.len()).is_some_and(|it| it.eq_ignore_ascii_case(head));
    let head = ["https://", "http://", "www."].into_iter().find(starts)?;
    // Un paréntesis que no se abrió en el link es de quien escribe. Las comillas y la barra invertida nunca son parte.
    let mut open = 0;
    let end = rest.find(|c: char| {
        open += i32::from(c == '(') - i32::from(c == ')');
        open < 0 || c.is_whitespace() || "<>\"\\".contains(c)
    });
    let link = rest[..end.unwrap_or(rest.len())].trim_end_matches(|c| ".,;:!?'…»”]}".contains(c));
    if !link.get(head.len()..)?.starts_with(char::is_alphanumeric) {
        return None;
    }
    Some((link, if head == "www." { format!("https://{link}") } else { link.to_owned() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_links_inside_a_message() {
        let links = |text| split(text).into_iter().filter_map(|(_, url)| url).collect::<Vec<_>>();
        for (text, expected) in [
            ("https://www.youtube.com/watch?v=MenPBh5YogM&t=3s", "https://www.youtube.com/watch?v=MenPBh5YogM&t=3s"),
            ("mirá esto: HTTP://a.com/ñandú, está bueno", "HTTP://a.com/ñandú"),
            ("(https://es.wikipedia.org/wiki/Rust_(lenguaje)).", "https://es.wikipedia.org/wiki/Rust_(lenguaje)"),
            ("está en www.a.com/x?u=http://b.com!", "https://www.a.com/x?u=http://b.com"),
            ("\"https://a.com\" /otro", "https://a.com"),
            (r"https://a.com/b\", "https://a.com/b"),
        ] {
            assert_eq!(links(text), [expected], "{text}");
        }
        assert_eq!(links("https://a.com\nhttps://b.com"), ["https://a.com", "https://b.com"]);
        for text in ["", "hola", "https://", "www.", "www.,", "http://)", "xhttps://a.com", "ñwww.a.com"] {
            assert!(links(text).is_empty(), "{text}");
        }
        for text in [r"file:///C:/Windows/a.exe", r"\\pc\a.exe", "ms-settings:", "javascript:alert(1)", "C:/a.exe"] {
            assert!(links(text).is_empty(), "{text}");
        }
        // No se pierde ni una letra del mensaje.
        let text = "¿viste (https://a.com/b)? …y www.c.com.";
        assert_eq!(split(text).iter().map(|(part, _)| *part).collect::<String>(), text);
    }

    /// Al cambiar una librería hay que repetir `python assets/licencias.py`.
    #[test]
    fn licences_match_what_is_used() {
        let (lock, notices) = (include_str!("../Cargo.lock"), include_str!("../LICENCIAS.txt"));
        let listed: Vec<(&str, &str)> =
            notices.lines().filter_map(|line| line.split_once(": ")?.0.split_once(' ')).collect();
        let field = |block: &str, name: &str| -> Option<String> {
            Some(block.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(" = \""))?.trim_end_matches('"').into())
        };
        let locked: Vec<_> = lock.split("[[package]]").filter_map(|b| Some((field(b, "name")?, field(b, "version")?))).collect();
        assert!(listed.len() > 300 && locked.len() > 300);
        for (name, version) in listed.iter() {
            if locked.iter().any(|(known, _)| known == name) {
                assert!(locked.iter().any(|(n, v)| n == name && v == version), "{name} {version} ya no se usa");
            }
        }
        let direct = include_str!("../Cargo.toml").split("[dependencies]").nth(1).unwrap().split("[build-").next().unwrap();
        let names = direct.lines().filter_map(|line| line.split_once(" = ")).map(|(name, _)| name);
        for name in names.filter(|name| !["version", "features"].contains(name)) {
            assert!(listed.iter().any(|(known, _)| *known == name), "falta {name}");
        }
    }

    /// Abre una pestaña en el navegador, que se cierra sola.
    #[test]
    #[ignore]
    fn real_the_browser_gets_the_whole_link() {
        use std::io::{BufRead, BufReader, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let path = format!("/?a=1,2&u=%USERNAME%&d=(z)&q={}", "0123456789".repeat(190));
        ask_desktop(&format!("http://{}{path}", server.local_addr().unwrap())).unwrap();
        let (mut page, _) = server.accept().unwrap();
        let mut asked = String::new();
        BufReader::new(&page).read_line(&mut asked).unwrap();
        let body = "<title>Prueba de Parlanda</title><script>window.close()</script>Se puede cerrar.";
        write!(page, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        assert_eq!(asked.trim_end(), format!("GET {path} HTTP/1.1"));
    }
}
