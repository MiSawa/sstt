use std::path::PathBuf;

#[derive(Debug, Clone, Default)]
pub struct Glossary {
    file: Option<PathBuf>,
}

impl Glossary {
    pub fn new(file: Option<PathBuf>) -> Self {
        Self { file }
    }

    pub fn keywords(&self) -> String {
        let text = self
            .file
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default();
        keywords(&text)
    }
}

pub fn keywords(glossary: &str) -> String {
    glossary
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('='))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_entry_is_a_line_of_written_form_and_reading() {
        assert_eq!(
            keywords("Haas=ハース\n  AIモデル \r\nThird Intelligence=サードインテリジェンス\n"),
            "Haas=ハース\nAIモデル\nThird Intelligence=サードインテリジェンス"
        );
    }

    #[test]
    fn blank_lines_and_entries_without_a_written_form_are_dropped() {
        assert_eq!(keywords("\n \n=ハース\nHaas=ハース\n"), "Haas=ハース");
        assert_eq!(keywords(""), "");
    }

    #[test]
    fn a_missing_file_is_an_empty_glossary() {
        assert_eq!(Glossary::new(None).keywords(), "");
        assert_eq!(
            Glossary::new(Some("/nonexistent/glossary".into())).keywords(),
            ""
        );
    }
}
