//! Private font storage. Only files written under their own content hash
//! are restored. Original documents are never changed or referenced on disk.
use gpui::TextSystem;
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use ttf_parser::{Face, name_id};

const MAX_FILE: u64 = 64 * 1024 * 1024;
const MAX_LIBRARY: u64 = 256 * 1024 * 1024;
const INVALID: &str = "无法识别字体，请选择有效的 TTF 或 OTF 文件";

#[derive(Clone)]
pub(super) struct CustomFont {
    pub family: String,
    pub monospace: bool,
    path: PathBuf,
    size: u64,
}

pub(super) struct Report {
    pub files: Vec<CustomFont>,
    pub first_family: Option<String>,
    pub errors: Vec<String>,
}

struct Document {
    data: Vec<u8>,
    families: Vec<String>,
    mono: bool,
    filename: String,
}

impl Document {
    fn read(path: &Path) -> Result<Self, &'static str> {
        let ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default();
        if !ext.eq_ignore_ascii_case("ttf") && !ext.eq_ignore_ascii_case("otf") {
            return Err("支持 TTF 和 OTF 字体文件");
        }
        let meta = fs::metadata(path).map_err(|_| "无法访问字体文件")?;
        if !meta.is_file() || meta.len() > MAX_FILE {
            return Err("请选择不超过 64 MB 的字体文件");
        }
        let mut data = Vec::with_capacity(meta.len() as usize);
        File::open(path)
            .and_then(|f| f.take(MAX_FILE + 1).read_to_end(&mut data))
            .map_err(|_| "无法读取字体文件")?;
        Self::parse(data)
    }

    fn parse(data: Vec<u8>) -> Result<Self, &'static str> {
        if data.len() as u64 > MAX_FILE || data.starts_with(b"ttcf") {
            return Err(INVALID);
        }
        let face = Face::parse(&data, 0).map_err(|_| INVALID)?;
        if face.number_of_glyphs() == 0
            || face.tables().cmap.is_none()
            || (face.tables().glyf.is_none()
                && face.tables().cff.is_none()
                && face.tables().cff2.is_none())
        {
            return Err(INVALID);
        }
        if !['m', 'M', '0'].iter().all(|&ch| {
            face.glyph_index(ch)
                .and_then(|id| face.glyph_hor_advance(id))
                .is_some_and(|width| width > 0)
        }) {
            return Err("缺少终端所需的字母或数字");
        }
        let mut names: Vec<_> = face
            .names()
            .into_iter()
            .filter(|n| matches!(n.name_id, name_id::TYPOGRAPHIC_FAMILY | name_id::FAMILY))
            .filter_map(|n| {
                let value = n.to_string()?.trim().to_owned();
                if value.is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
                    return None;
                }
                Some((
                    n.language_id != 0x409,
                    n.name_id != name_id::TYPOGRAPHIC_FAMILY,
                    value,
                ))
            })
            .collect();
        names.sort();
        let families: Vec<String> = names.into_iter().map(|(_, _, name)| name).collect();
        if families.is_empty() {
            return Err("缺少可识别的字体名称");
        }
        let mono = face.is_monospaced();
        let ext = if data.starts_with(b"OTTO") {
            "otf"
        } else {
            "ttf"
        };
        let filename = format!("{:x}.{ext}", Sha256::digest(&data));
        Ok(Self {
            data,
            families,
            mono,
            filename,
        })
    }

    /// The temporary file and destination share a directory. Never clobber
    /// somebody else's file if two windows import the same face at once.
    fn save(&self, directory: &Path) -> Result<bool, &'static str> {
        let error = "无法保存字体，请检查磁盘空间和目录权限";
        fs::create_dir_all(directory).map_err(|_| error)?;
        let mut tmp = tempfile::NamedTempFile::new_in(directory).map_err(|_| error)?;
        tmp.write_all(&self.data).map_err(|_| error)?;
        tmp.as_file().sync_all().map_err(|_| error)?;
        let dest = directory.join(&self.filename);
        match tmp.persist_noclobber(&dest) {
            Ok(_) => Ok(true),
            Err(e)
                if e.error.kind() == ErrorKind::AlreadyExists
                    && !dest.is_symlink()
                    && fs::metadata(&dest)
                        .is_ok_and(|m| m.is_file() && m.len() == self.data.len() as u64)
                    && fs::read(&dest).is_ok_and(|existing| existing == self.data) =>
            {
                Ok(false)
            }
            Err(_) => Err(error),
        }
    }
}

impl Report {
    fn add(
        &mut self,
        dir: &Path,
        path: &Path,
        import: bool,
        system: &TextSystem,
    ) -> Result<String, &'static str> {
        let doc = Document::read(path)?;
        let dest = dir.join(&doc.filename);
        if !import && (dest != path || path.is_symlink()) {
            return Err("已跳过校验不通过的字体");
        }
        if let Some(loaded) = self.files.iter().find(|file| file.path == dest) {
            return Ok(loaded.family.clone());
        }
        let size = doc.data.len() as u64;
        if self.files.iter().map(|f| f.size).sum::<u64>() + size > MAX_LIBRARY {
            return Err("已导入字体超过 256 MB，请先移除不用的字体");
        }
        let created = import && doc.save(dir)?;
        let registration = system.add_fonts(vec![Cow::Owned(doc.data)]);
        let names = system.all_font_names();
        let family = doc.families.into_iter().find_map(|name| {
            names
                .iter()
                .find(|n| n.eq_ignore_ascii_case(&name))
                .cloned()
        });
        match (registration, family) {
            (Ok(()), Some(family)) => {
                self.files.push(CustomFont {
                    path: dest,
                    family: family.clone(),
                    monospace: doc.mono,
                    size,
                });
                Ok(family)
            }
            _ => {
                if created {
                    let _ = fs::remove_file(dest);
                }
                Err("系统无法加载该字体")
            }
        }
    }
}

pub(super) fn load(
    dir: &Path,
    paths: Option<Vec<PathBuf>>,
    files: Vec<CustomFont>,
    system: &TextSystem,
) -> Report {
    let mut report = Report {
        files,
        first_family: None,
        errors: Vec::new(),
    };
    if dir.is_symlink() {
        report.errors.push("字体目录不能是符号链接".into());
        return report;
    }
    let import = paths.is_some();
    let files = match paths {
        Some(paths) => paths,
        None => {
            let mut paths = Vec::new();
            match dir.read_dir() {
                Ok(entries) => {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.file_stem().and_then(|s| s.to_str()).is_some_and(|s| {
                            s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
                        }) && !path.is_symlink()
                        {
                            paths.push(path);
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(_) => report.errors.push("无法读取字体目录".into()),
            }
            paths.sort();
            paths
        }
    };
    for path in files {
        match report.add(dir, &path, import, system) {
            Ok(family) => {
                report.first_family.get_or_insert(family);
            }
            Err(err) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                report.errors.push(format!("{name} · {err}"));
            }
        }
    }
    report
}

pub(super) fn remove(files: Vec<CustomFont>, family: &str) -> Report {
    let mut report = Report {
        files: Vec::new(),
        first_family: None,
        errors: Vec::new(),
    };
    for file in files {
        if file.family != family {
            report.files.push(file);
        } else if !file.path.parent().is_some_and(Path::is_symlink)
            && !file.path.is_symlink()
            && (fs::remove_file(&file.path).is_ok() || matches!(file.path.try_exists(), Ok(false)))
        {
            continue;
        } else {
            report.files.push(file);
            report
                .errors
                .push("无法移除字体副本，请检查目录权限".into());
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::fonts::BUILTINS;

    #[test]
    fn valid_fonts_have_readable_names_and_are_stored_once_under_a_digest() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("fonts");
        for (family, faces) in BUILTINS {
            for face in *faces {
                let doc = Document::parse(face.to_vec()).unwrap();
                assert_eq!(doc.families[0], *family);
                assert!(doc.save(&dir).unwrap());
                assert!(!doc.save(&dir).unwrap());
                let copy = dir.join(&doc.filename);
                assert_eq!(Document::read(&copy).unwrap().filename, doc.filename);
                fs::write(&copy, b"modified").unwrap();
                assert!(doc.save(&dir).is_err());
                assert_eq!(fs::read(copy).unwrap(), b"modified");
            }
        }
    }

    #[test]
    fn bad_fonts_are_rejected_before_creating_the_library() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fake.ttf");
        fs::write(&path, b"\0\x01\0\0invalid").unwrap();
        assert!(Document::read(&path).is_err());
        File::create(&path).unwrap().set_len(MAX_FILE + 1).unwrap();
        assert!(Document::read(&path).is_err());
        assert!(Document::read(tmp.path()).is_err());
        let wrong = tmp.path().join("not-a-font.txt");
        fs::write(&wrong, BUILTINS[0].1[0]).unwrap();
        assert!(Document::read(&wrong).is_err());
    }
}
