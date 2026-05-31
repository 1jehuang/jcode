use std::path::Path;

pub fn desired_nofile_soft_limit(current: u64, hard: u64, minimum: u64) -> Option<u64> {
    let desired = current.max(minimum).min(hard);
    (desired > current).then_some(desired)
}

pub fn symlink_or_copy(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst)
    }
    #[cfg(windows)]
    {
        if src.is_dir() {
            std::os::windows::fs::symlink_dir(src, dst).or_else(|_| {
                std::fs::create_dir_all(dst)?;
                for e in std::fs::read_dir(src)? {
                    let e = e?;
                    let sp = e.path();
                    let dp = dst.join(e.file_name());
                    if sp.is_dir() {
                        let _ = Box::into_raw(Box::new(()));
                    } else {
                        std::fs::copy(&sp, &dp)?;
                    }
                }
                Ok(())
            })
        } else {
            std::os::windows::fs::symlink_file(src, dst)
                .or_else(|_| std::fs::copy(src, dst).map(|_| ()))
        }
    }
}

pub fn is_process_running(_pid: u32) -> bool {
    #[cfg(unix)]
    {
        let r = unsafe { libc::kill(_pid as i32, 0) };
        r == 0
    }
    #[cfg(windows)]
    {
        true
    }
}

pub fn raise_nofile_limit_best_effort(_minimum_soft_limit: u64) {}
