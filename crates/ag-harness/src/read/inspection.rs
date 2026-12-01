//! Repository listing, literal search, diff, and revision `show` actions for
//! the `read` tool, with bounded results.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::command::RepositoryCommandOutput;
use super::output::{fitting_prefix, longest_fitting};
use super::runtime::{
    DEFAULT_RESULT_LINES, MAX_READ_BYTES, MAX_READ_LINES, MAX_UNTRACKED_DIFF_FILES, ReadTool,
};
use super::{InspectionError, ReadError, ResultFits};
use crate::tool::{MAX_TOOL_RESULT_BYTES, ReadArguments, ReadSide};
use crate::{ComparisonBase, schema_contract};

/// `hint` of a `search` that matched nothing, since models often search
/// for prose that never appears in code.
const NO_MATCHES_HINT: &str = "No matches. `search` finds the query literally, not as a regular \
                               expression or a description: search for an identifier, a \
                               distinctive code fragment, or an exact error string from the \
                               source, or a shorter part of one.";
/// Addition to [`NO_MATCHES_HINT`] for a case-sensitive search.
const CASE_SENSITIVE_HINT: &str =
    "Matching is case-sensitive; set `ignore_case` to true to match any letter case.";

#[derive(Serialize)]
struct InspectionOutput<'a, T> {
    action: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    comparison_base: Option<&'a str>,
    result: T,
    truncated: bool,
}

impl ReadTool {
    pub(super) async fn list(
        &self,
        arguments: &ReadArguments,
        fits: ResultFits<'_>,
    ) -> Result<(String, String), InspectionError> {
        let mut command = vec![
            "ls-files".to_string(),
            "--cached".to_string(),
            "--others".to_string(),
            "--exclude-standard".to_string(),
            "-z".to_string(),
            "--".to_string(),
        ];
        command.push(arguments.path_filter().unwrap_or(".").to_string());
        let output = self
            .run_command(command, &[0])
            .await?
            .retain_complete_records(0);
        let paths = output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .map(|path| {
                std::str::from_utf8(path)
                    .map(str::to_string)
                    .map_err(|_| InspectionError::InvalidUtf8)
            })
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(path) = arguments.path_filter()
            && paths.is_empty()
        {
            return Err(InspectionError::PathMatchesNothing {
                path: path.to_string(),
            });
        }
        let (paths, limited) = Self::limit_items(paths, arguments.limit());
        let truncated = limited || output.truncated;
        let summary = arguments.path_filter().unwrap_or(".").to_string();

        Ok((
            Self::bounded_items_result("list", &paths, truncated, None, fits),
            summary,
        ))
    }

    pub(super) async fn search(
        &self,
        arguments: &ReadArguments,
        query: &str,
        fits: ResultFits<'_>,
    ) -> Result<(String, String), InspectionError> {
        let mut command = vec![
            "grep".to_string(),
            "--untracked".to_string(),
            "-n".to_string(),
            "-I".to_string(),
            "-F".to_string(),
        ];
        if arguments.ignore_case() {
            command.push("-i".to_string());
        }
        command.extend(["-e".to_string(), query.to_string(), "--".to_string()]);
        command.push(arguments.path_filter().unwrap_or(".").to_string());
        let root = self.repository_root().await?;
        let output = self
            .run_command_at(&root, command, &[0, 1])
            .await?
            .retain_complete_records(b'\n');
        let text = std::str::from_utf8(&output.stdout).map_err(|_| InspectionError::InvalidUtf8)?;
        let matches = text.lines().map(str::to_string).collect::<Vec<_>>();
        if let Some(path) = arguments.path_filter()
            && matches.is_empty()
        {
            self.ensure_path_matches(&root, path).await?;
        }
        let hint = matches.is_empty().then(|| {
            if arguments.ignore_case() {
                NO_MATCHES_HINT.to_string()
            } else {
                format!("{NO_MATCHES_HINT} {CASE_SENSITIVE_HINT}")
            }
        });
        let (matches, limited) = Self::limit_items(matches, arguments.limit());
        let result = Self::bounded_items_result(
            "search",
            &matches,
            limited || output.truncated,
            hint.as_deref(),
            fits,
        );

        Ok((result, query.to_string()))
    }

    /// Rejects a search path that matches no listable repository file, so an
    /// invented path gets a corrective error instead of an empty result.
    async fn ensure_path_matches(&self, root: &Path, path: &str) -> Result<(), InspectionError> {
        let command = [
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            path,
        ]
        .map(str::to_string)
        .to_vec();
        let output = self.run_command_at(root, command, &[0]).await?;
        if output.stdout.is_empty() {
            return Err(InspectionError::PathMatchesNothing {
                path: path.to_string(),
            });
        }

        Ok(())
    }

    pub(super) async fn diff(
        &self,
        arguments: &ReadArguments,
        fits: ResultFits<'_>,
    ) -> Result<(String, String), InspectionError> {
        let base = self.comparison_oid()?;
        let root = self.repository_root().await?;
        let mut command = vec![
            "--no-replace-objects".to_string(),
            "diff".to_string(),
            "--no-ext-diff".to_string(),
            "--no-textconv".to_string(),
            // Git would otherwise run `git status` inside each tracked
            // submodule path, and so the configuration of whatever
            // repository commands left there.
            "--ignore-submodules=all".to_string(),
            "--relative".to_string(),
            "--unified=20".to_string(),
            base.to_string(),
            "--".to_string(),
        ];
        command.push(arguments.path_filter().unwrap_or(".").to_string());
        let output = self
            .run_command_at(&root, command, &[0])
            .await?
            .retain_complete_records(b'\n');
        let (mut text, mut truncated) = Self::bounded_inspection_text(output)?;
        if !truncated {
            let mut untracked_command = vec![
                "ls-files".to_string(),
                "--others".to_string(),
                "--exclude-standard".to_string(),
                "-z".to_string(),
                "--".to_string(),
            ];
            untracked_command.push(arguments.path_filter().unwrap_or(".").to_string());
            let untracked_output = self
                .run_command_at(&root, untracked_command, &[0])
                .await?
                .retain_complete_records(0);
            truncated = untracked_output.truncated;
            let untracked_paths = untracked_output
                .stdout
                .split(|byte| *byte == 0)
                .filter(|path| !path.is_empty())
                .map(|path| {
                    std::str::from_utf8(path)
                        .map(str::to_string)
                        .map_err(|_| InspectionError::InvalidUtf8)
                })
                .collect::<Result<Vec<_>, _>>()?;
            if untracked_paths.len() > MAX_UNTRACKED_DIFF_FILES {
                truncated = true;
            }
            if !truncated {
                for path in untracked_paths.into_iter().take(MAX_UNTRACKED_DIFF_FILES) {
                    let command = vec![
                        "diff".to_string(),
                        "--no-index".to_string(),
                        "--no-ext-diff".to_string(),
                        "--no-textconv".to_string(),
                        "--unified=20".to_string(),
                        "--".to_string(),
                        "/dev/null".to_string(),
                        path,
                    ];
                    let output = self
                        .run_command_at(&root, command, &[0, 1])
                        .await?
                        .retain_complete_records(b'\n');
                    let (addition, addition_truncated) = Self::bounded_inspection_text(output)?;
                    let append_truncated = Self::append_bounded_diff(&mut text, &addition);
                    truncated |= addition_truncated || append_truncated;
                    if truncated {
                        break;
                    }
                }
            }
        }

        Ok((
            Self::bounded_text_result("diff", &text, truncated, Some(base), fits)?,
            base.to_string(),
        ))
    }

    /// Encodes `items`, with any `hint` on what to try next, within
    /// [`MAX_TOOL_RESULT_BYTES`] and as a result `fits` accepts, keeping the
    /// longest run of leading whole items, else the first bytes of the first
    /// item, and marks a cut result truncated. The result is empty only when
    /// not even one byte fits.
    pub(super) fn bounded_items_result(
        action: &str,
        items: &[String],
        truncated: bool,
        hint: Option<&str>,
        fits: ResultFits<'_>,
    ) -> String {
        let accepts = |encoded: &str| encoded.len() <= MAX_TOOL_RESULT_BYTES && fits(encoded);
        let encode = |items: &[String], truncated| {
            let mut result = serde_json::json!({
                "action": action,
                "result": items,
                "truncated": truncated,
            });
            if let Some(hint) = hint {
                result["hint"] = hint.into();
            }

            result.to_string()
        };
        let encoded = encode(items, truncated);
        if accepts(&encoded) {
            return encoded;
        }

        let fitting_items =
            longest_fitting(items.len(), |count| accepts(&encode(&items[..count], true)));
        if fitting_items == 0
            && let Some(first) = items.first()
        {
            let bytes = fitting_prefix(first, |prefix| {
                accepts(&encode(&[prefix.to_string()], true))
            });

            let shown = (bytes > 0)
                .then(|| first[..bytes].to_string())
                .into_iter()
                .collect::<Vec<_>>();

            return encode(&shown, true);
        }

        encode(&items[..fitting_items], true)
    }

    /// Encodes `text` within [`MAX_TOOL_RESULT_BYTES`] and as a result
    /// `fits` accepts, keeping its longest run of leading whole lines, else
    /// the first bytes of its first line, and marks a cut result truncated.
    /// The result is empty only when not even one byte fits.
    pub(super) fn bounded_text_result(
        action: &str,
        text: &str,
        truncated: bool,
        comparison_base: Option<&str>,
        fits: ResultFits<'_>,
    ) -> Result<String, ReadError> {
        let accepts = |encoded: &str| encoded.len() <= MAX_TOOL_RESULT_BYTES && fits(encoded);
        let encode = |result: &str, truncated| {
            serde_json::to_string(&InspectionOutput {
                action,
                comparison_base,
                result,
                truncated,
            })
        };
        let encoded = encode(text, truncated)?;
        if accepts(&encoded) {
            return Ok(encoded);
        }

        let boundaries = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(index, _)| index + 1))
            .filter(|boundary| *boundary < text.len())
            .chain(std::iter::once(text.len()))
            .collect::<Vec<_>>();
        let fitting_boundary = longest_fitting(boundaries.len() - 1, |index| {
            encode(&text[..boundaries[index]], true).is_ok_and(|candidate| accepts(&candidate))
        });
        let end = if fitting_boundary == 0 {
            let first_line = text.split('\n').next().unwrap_or_default();

            fitting_prefix(first_line, |prefix| {
                encode(prefix, true).is_ok_and(|candidate| accepts(&candidate))
            })
        } else {
            boundaries[fitting_boundary]
        };

        encode(&text[..end], true).map_err(ReadError::from)
    }

    pub(super) fn bounded_inspection_text(
        output: RepositoryCommandOutput,
    ) -> Result<(String, bool), InspectionError> {
        let mut text =
            String::from_utf8(output.stdout).map_err(|_| InspectionError::InvalidUtf8)?;
        let truncated = output.truncated || text.len() > MAX_READ_BYTES;
        if truncated {
            let mut boundary = MAX_READ_BYTES.min(text.len());
            while !text.is_char_boundary(boundary) {
                boundary -= 1;
            }
            text.truncate(boundary);
        }

        Ok((text, truncated))
    }

    pub(super) fn append_bounded_diff(diff: &mut String, addition: &str) -> bool {
        let separator = usize::from(!diff.is_empty() && !diff.ends_with('\n'));
        let available = MAX_READ_BYTES.saturating_sub(diff.len());
        if separator + addition.len() <= available {
            if separator > 0 {
                diff.push('\n');
            }
            diff.push_str(addition);

            return false;
        }
        if separator > 0 && available > 0 {
            diff.push('\n');
        }
        let available = MAX_READ_BYTES.saturating_sub(diff.len());
        let mut boundary = available.min(addition.len());
        while !addition.is_char_boundary(boundary) {
            boundary -= 1;
        }
        diff.push_str(&addition[..boundary]);

        true
    }

    pub(super) async fn show(
        &self,
        arguments: &ReadArguments,
        path: &str,
        side: ReadSide,
        fits: ResultFits<'_>,
    ) -> Result<(String, String), InspectionError> {
        let revision = match side {
            ReadSide::Base => self.comparison_oid()?,
            ReadSide::Head => "HEAD",
        };
        let root = self.repository_root().await?;
        let prefix = self.repository_prefix(&root).await?;
        let mut command = vec![
            "cat-file".to_string(),
            "blob".to_string(),
            format!("{revision}:{prefix}{path}"),
        ];
        if side == ReadSide::Base {
            command.insert(0, "--no-replace-objects".to_string());
        }
        let output = self.run_large_command_at(&root, command, &[0]).await?;
        let mut output = Self::read(
            Box::new(Cursor::new(output.stdout)),
            arguments,
            path.to_string(),
            output.truncated,
        )
        .await?;

        if side == ReadSide::Base {
            output.comparison_base = Some(revision.to_string());
        }

        let (result, _) = output.to_tool_result_within(fits)?;

        Ok((result, format!("{revision}:{path}")))
    }

    fn comparison_oid(&self) -> Result<&str, InspectionError> {
        self.comparison_base
            .as_ref()
            .map(ComparisonBase::oid)
            .ok_or_else(|| InspectionError::RepositoryCommandRejected {
                detail: "comparison base is not configured by the host".to_string(),
            })
    }

    async fn repository_prefix(&self, root: &Path) -> Result<String, InspectionError> {
        let output = self
            .run_command_at(
                root,
                vec!["rev-parse".to_string(), "--show-prefix".to_string()],
                &[0],
            )
            .await?;
        if output.truncated {
            return Err(InspectionError::RepositoryCommandRejected {
                detail: "Git returned a truncated repository prefix".to_string(),
            });
        }
        let prefix = std::str::from_utf8(&output.stdout)
            .map_err(|_| InspectionError::InvalidUtf8)?
            .trim_end_matches(['\n', '\r']);
        if prefix.starts_with('/')
            || prefix.contains(['\0', '\n', '\r', '\\'])
            || prefix.split('/').any(|part| part == "..")
        {
            return Err(InspectionError::RepositoryCommandRejected {
                detail: "Git returned an invalid repository prefix".to_string(),
            });
        }

        Ok(prefix.to_string())
    }

    async fn run_command(
        &self,
        arguments: Vec<String>,
        accepted_codes: &[i32],
    ) -> Result<RepositoryCommandOutput, InspectionError> {
        let root = self.repository_root().await?;

        self.run_command_at(&root, arguments, accepted_codes).await
    }

    async fn repository_root(&self) -> Result<PathBuf, InspectionError> {
        self.file_system
            .canonicalize(&self.repository_root)
            .await
            .map_err(|source| ReadError::RepositoryRoot { source }.into())
    }

    async fn run_command_at(
        &self,
        root: &Path,
        arguments: Vec<String>,
        accepted_codes: &[i32],
    ) -> Result<RepositoryCommandOutput, InspectionError> {
        let output = self
            .command_runner
            .run(root, &arguments)
            .await
            .map_err(|source| InspectionError::RepositoryCommand { source })?;
        Self::validate_command_output(output, accepted_codes)
    }

    async fn run_large_command_at(
        &self,
        root: &Path,
        arguments: Vec<String>,
        accepted_codes: &[i32],
    ) -> Result<RepositoryCommandOutput, InspectionError> {
        let output = self
            .command_runner
            .run_large(root, &arguments)
            .await
            .map_err(|source| InspectionError::RepositoryCommand { source })?;
        Self::validate_command_output(output, accepted_codes)
    }

    fn validate_command_output(
        output: RepositoryCommandOutput,
        accepted_codes: &[i32],
    ) -> Result<RepositoryCommandOutput, InspectionError> {
        if !output
            .code
            .is_some_and(|code| accepted_codes.contains(&code))
        {
            let detail = String::from_utf8_lossy(&output.stderr);

            return Err(InspectionError::RepositoryCommandRejected {
                detail: schema_contract::bounded_diagnostic(detail.trim()),
            });
        }

        Ok(output)
    }

    fn limit_items<T>(mut items: Vec<T>, requested: Option<u64>) -> (Vec<T>, bool) {
        let limit = requested
            .unwrap_or(DEFAULT_RESULT_LINES)
            .min(MAX_READ_LINES);
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let truncated = items.len() > limit;
        items.truncate(limit);

        (items, truncated)
    }
}
