//! El permiso del Firewall de Windows. Sin él, Windows descarta lo que manda un amigo cuyo router usa
//! otro puerto para cada destino, y con esa persona nunca hay conexión directa.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use windows::{
    Win32::{
        Foundation::{CloseHandle, MAX_PATH, WAIT_OBJECT_0},
        NetworkManagement::WindowsFirewall::*,
        System::{
            Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IDispatch},
            Ole::IEnumVARIANT,
            SystemInformation::GetSystemDirectoryW,
            Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject},
            Variant::VARIANT,
        },
        UI::{
            Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::SW_HIDE,
        },
    },
    core::{HSTRING, Interface, PCWSTR, w},
};

/// Si a este programa no le llega lo que no pidió. Ante la duda, no: no hay nada que ofrecer.
pub fn blocks() -> bool {
    std::env::current_exe().is_ok_and(|exe| allows(&exe).is_ok_and(|allowed| !allowed))
}

fn allows(exe: &Path) -> Result<bool> {
    unsafe {
        let policy: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?;
        let current = policy.CurrentProfileTypes()?;
        let mut closed = false;
        for profile in [NET_FW_PROFILE2_DOMAIN, NET_FW_PROFILE2_PRIVATE, NET_FW_PROFILE2_PUBLIC] {
            closed |= current & profile.0 != 0
                && policy.get_FirewallEnabled(profile)?.as_bool()
                && policy.get_DefaultInboundAction(profile)? == NET_FW_ACTION_BLOCK;
        }
        if !closed {
            return Ok(true);
        }
        let exe = exe.to_string_lossy().to_lowercase();
        let rules: IEnumVARIANT = policy.Rules()?._NewEnum()?.cast()?;
        loop {
            let (mut next, mut count) = ([VARIANT::default()], 0);
            rules.Next(&mut next, &mut count).ok()?;
            if count == 0 {
                return Ok(false);
            }
            let rule: INetFwRule = IDispatch::try_from(&next[0])?.cast()?;
            // Las que valen para cualquier programa no lo nombran, y ahí la lectura falla.
            let ours = rule.ApplicationName().is_ok_and(|name| name.to_string().to_lowercase() == exe);
            if ours
                && rule.Enabled()?.as_bool()
                && rule.Direction()? == NET_FW_RULE_DIR_IN
                && rule.Action()? == NET_FW_ACTION_ALLOW
                && [NET_FW_IP_PROTOCOL_UDP.0, NET_FW_IP_PROTOCOL_ANY.0].contains(&rule.Protocol()?)
                && rule.Profiles()? & current == current
            {
                return Ok(true);
            }
        }
    }
}

/// Pide permiso de administrador y deja entrar UDP solo a este programa. Espera la respuesta.
pub fn allow() -> Result<()> {
    let exe = std::env::current_exe()?;
    let rule = format!(
        "advfirewall firewall add rule name=\"Parlanda\" dir=in action=allow protocol=UDP profile=any program=\"{}\"",
        exe.display()
    );
    netsh(&rule)
}

/// Lo corre como administrador, con la confirmación de Windows, y espera a que termine bien.
fn netsh(order: &str) -> Result<()> {
    let (netsh, order) = (HSTRING::from(system_folder()?.join("netsh.exe").as_path()), HSTRING::from(order));
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut ask = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(netsh.as_ptr()),
            lpParameters: PCWSTR(order.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        ShellExecuteExW(&mut ask).context("sin permiso")?;
        let mut code = u32::MAX;
        let ended = WaitForSingleObject(ask.hProcess, INFINITE) == WAIT_OBJECT_0;
        let read = GetExitCodeProcess(ask.hProcess, &mut code);
        let _ = CloseHandle(ask.hProcess);
        read?;
        ensure!(ended && code == 0, "Windows no aceptó la regla");
    }
    Ok(())
}

/// Con la ruta completa: lo que se abre como administrador no puede salir de otra carpeta.
fn system_folder() -> Result<PathBuf> {
    let mut path = [0; MAX_PATH as usize];
    let length = unsafe { GetSystemDirectoryW(Some(&mut path)) } as usize;
    ensure!(length > 0 && length < path.len(), "no se encontró la carpeta de Windows");
    Ok(String::from_utf16(&path[..length])?.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::COINIT_MULTITHREADED;

    #[test]
    fn asks_windows_about_a_program() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        assert!(system_folder().unwrap().join("netsh.exe").is_file());
        // Lo que conteste depende del equipo: acá importa que Windows entienda la pregunta.
        allows(Path::new(r"C:\no existe\Parlanda.exe")).unwrap();
    }

    /// Con el firewall encendido y permiso para la app publicada.
    #[test]
    #[ignore]
    fn real_firewall_tells_who_is_allowed() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let published = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"publicar\Parlanda.exe");
        let started = std::time::Instant::now();
        assert!(allows(&published).unwrap());
        eprintln!("leer las reglas: {:?}", started.elapsed());
        assert!(!allows(Path::new(r"C:\no existe\Parlanda.exe")).unwrap());
        assert!(blocks(), "el programa de prueba no tiene permiso");
        // La misma vía que "Permitir", solo para mirar: puede pedir confirmación.
        netsh("advfirewall firewall show rule name=\"Parlanda\"").unwrap();
        assert!(netsh("advfirewall firewall show rule name=\"no existe\"").is_err());
    }
}
