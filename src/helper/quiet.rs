//! 后台子进程和界面使用同一个 Windows 子系统的可执行文件。
//! 在启动信息里关闭系统的忙碌光标，选文件等有界面的子进程仍然走普通 Command。
use std::io::{self, PipeReader, PipeWriter};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Threading::*;

pub(super) fn finish(child: OwnedHandle, terminate: bool) {
    let h = HANDLE(child.as_raw_handle());
    unsafe {
        if terminate { let _ = TerminateProcess(h, 1); }
        WaitForSingleObject(h, INFINITE);
    }
}

/// args 仅传内部固定开关，不拼接用户输入。管道留在父进程的一端始终不可继承。
pub(super) fn spawn(args: &str) -> io::Result<(OwnedHandle, PipeWriter, PipeReader)> {
    let exe = std::env::current_exe()?;
    let mut cmd: Vec<u16> = [b'"' as u16].into_iter().chain(exe.as_os_str().encode_wide())
        .chain("\" ".encode_utf16()).chain(args.encode_utf16()).chain([0]).collect();
    let exe = HSTRING::from(exe.as_os_str());
    let (stdin, input) = io::pipe()?;
    let (output, stdout) = io::pipe()?;
    let stderr = std::fs::File::options().write(true).open(r"\\.\NUL")?;
    let handles = [HANDLE(stdin.as_raw_handle()), HANDLE(stdout.as_raw_handle()), HANDLE(stderr.as_raw_handle())];
    unsafe {
        // 同时启动多个助手时，子进程只能带走自己这三个句柄，否则会互相阻塞管道 EOF。
        let mut n = 0;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut n);
        if n == 0 { return Err(io::Error::last_os_error()); }
        let mut buf = vec![0usize; n.div_ceil(size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut n)?;
        let mut pi = PROCESS_INFORMATION::default();
        // 初始化成功后，无论哪一步失败都先释放属性表，再返回错误。
        let result = (|| -> windows::core::Result<()> {
            for h in handles { SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)?; }
            UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(handles.as_ptr().cast()), size_of_val(&handles), None, None)?;
            let mut si = STARTUPINFOEXW { lpAttributeList: list, ..Default::default() };
            si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            si.StartupInfo.dwFlags = STARTF_USESTDHANDLES | STARTF_FORCEOFFFEEDBACK;
            [si.StartupInfo.hStdInput, si.StartupInfo.hStdOutput, si.StartupInfo.hStdError] = handles;
            CreateProcessW(&exe, Some(PWSTR(cmd.as_mut_ptr())), None, None, true,
                CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT, None, None,
                &si as *const STARTUPINFOEXW as *const STARTUPINFOW, &mut pi)
        })();
        DeleteProcThreadAttributeList(list);
        result?;
        let _ = CloseHandle(pi.hThread);
        Ok((OwnedHandle::from_raw_handle(pi.hProcess.0), input, output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Read, Write};

    #[test]
    fn quiet_uses_pipes_without_startup_feedback() {
        // 只启动测试程序里的本测试，检查子进程实际收到的标志和双向管道，不运行桌面程序。
        if std::env::args().any(|a| a == "deskglaze_stdio_probe") {
            let mut si = STARTUPINFOW::default();
            unsafe { GetStartupInfoW(&mut si); }
            assert!(si.dwFlags.contains(STARTF_FORCEOFFFEEDBACK | STARTF_USESTDHANDLES));
            let mut request = String::new();
            std::io::stdin().lock().read_line(&mut request).unwrap();
            println!("reply:{}", request.trim_end());
            return;
        }
        let (child, mut input, mut output) = spawn("--exact helper::quiet::tests::quiet_uses_pipes_without_startup_feedback deskglaze_stdio_probe --nocapture").unwrap();
        writeln!(input, "icon").unwrap();
        drop(input);
        let mut reply = String::new();
        output.read_to_string(&mut reply).unwrap();
        finish(child, false);
        assert!(reply.contains("reply:icon"), "{reply}");
    }
}
