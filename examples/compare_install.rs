use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    let mut a = File::open(a)?;
    let mut b = File::open(b)?;
    let mut left = a.metadata()?.len();
    if left != b.metadata()?.len() {
        return Ok(false);
    }
    let mut x = vec![0; 65536];
    let mut y = vec![0; 65536];
    while left > 0 {
        let n = left.min(x.len() as u64) as usize;
        a.read_exact(&mut x[..n])?;
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
        left -= n as u64;
    }
    Ok(true)
}

fn compare(source: &Path, target: &Path) -> io::Result<bool> {
    if fs::canonicalize(source)? == fs::canonicalize(target)? {
        return Err(io::Error::other("same directory"));
    }
    let mut count = 0;
    let mut ok = true;
    for entry in fs::read_dir(source)? {
        let e = entry?;
        if !e.file_type()?.is_file() {
            return Err(io::Error::other("expected flat INSDIR"));
        }
        let dest = target.join(e.file_name());
        let status = if !dest.try_exists()? {
            "missing"
        } else if !dest.symlink_metadata()?.is_file() || !same_bytes(&e.path(), &dest)? {
            "different"
        } else {
            "equal"
        };
        println!("{:?}: {status}", e.file_name());
        ok &= status == "equal";
        count += 1;
    }
    let sfo = target.join("PARAM.SFO").is_file();
    println!("PARAM.SFO present: {sfo}");
    Ok(count > 0 && ok && sfo)
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 2 {
        return Err(io::Error::other(
            "expected INSDIR and PPSSPP install directory",
        ));
    }
    if !compare(Path::new(&args[0]), Path::new(&args[1]))? {
        return Err(io::Error::other("installation mismatch or incomplete"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn comparison() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("hunex-check-{}", std::process::id()));
        fs::create_dir(&root)?;
        let src = root.join("disc");
        let dst = root.join("install");
        fs::create_dir(&src)?;
        fs::create_dir(&dst)?;
        let mut data = vec![7; 65537];
        fs::write(src.join("a"), &data)?;
        assert!(!compare(&src, &dst)?);
        fs::write(dst.join("a"), &data)?;
        assert!(!compare(&src, &dst)?);
        fs::write(dst.join("PARAM.SFO"), b"test")?;
        assert!(compare(&src, &dst)?);
        data[65536] = 0;
        fs::write(dst.join("a"), &data)?;
        assert!(!compare(&src, &dst)?);
        assert!(compare(&src, &src).is_err());
        for file in [src.join("a"), dst.join("a"), dst.join("PARAM.SFO")] {
            fs::remove_file(file)?
        }
        for dir in [src, dst, root] {
            fs::remove_dir(dir)?
        }
        Ok(())
    }
}
