//! Immutable records shared by directory-removal planning and execution.
//!
//! Ported from `template_press.rebrand.removal_types`.

/// One frozen file-removal target, either declared directly or expanded from a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalMember {
    /// Original audit path recorded in source coordinates.
    pub file: String,
    /// Current path on disk (updated through executed rename passes).
    pub current_file: String,
    /// Declared human rationale for the removal.
    pub reason: String,
    /// Owning directory declaration path when expanded from `[[remove]] dir = ...`.
    pub source_dir: Option<String>,
    /// Whether an already-absent file is permitted (satisfied by a prior receipt).
    pub missing_ok: bool,
}

/// One frozen `[[remove]] dir = ...` declaration and its expanded regular-file members.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryRemoval {
    /// Original declared directory path in source coordinates.
    pub dir: String,
    /// Current directory path on disk (translated through renames).
    pub current_dir: String,
    /// Declared human rationale for removing the directory.
    pub reason: String,
    /// Sorted frozen members inside this directory.
    pub members: Vec<RemovalMember>,
}

/// Complete frozen removal plan covering file declarations, active directories, and carried history.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemovalPlan {
    /// Direct `[[remove]] file = ...` targets.
    pub files: Vec<RemovalMember>,
    /// Active `[[remove]] dir = ...` targets with frozen members.
    pub directories: Vec<DirectoryRemoval>,
    /// Validated directory history carried forward from a prior receipt for inactive declarations.
    pub retained_history: Vec<DirectoryRemoval>,
}

impl RemovalPlan {
    /// Return every active file member followed by every active directory's frozen members.
    #[must_use]
    pub fn members(&self) -> Vec<&RemovalMember> {
        let mut all: Vec<&RemovalMember> = self.files.iter().collect();
        for directory in &self.directories {
            all.extend(directory.members.iter());
        }
        all
    }
}

#[cfg(test)]
mod tests {
    use super::{DirectoryRemoval, RemovalMember, RemovalPlan};

    #[test]
    fn removal_plan_members_flattens_files_and_directory_members_in_order() {
        let direct = RemovalMember {
            file: "a.txt".to_owned(),
            current_file: "a.txt".to_owned(),
            reason: "direct".to_owned(),
            source_dir: None,
            missing_ok: false,
        };
        let dir_member = RemovalMember {
            file: "docs/old/b.md".to_owned(),
            current_file: "docs/old/b.md".to_owned(),
            reason: "legacy".to_owned(),
            source_dir: Some("docs/old".to_owned()),
            missing_ok: false,
        };
        let plan = RemovalPlan {
            files: vec![direct.clone()],
            directories: vec![DirectoryRemoval {
                dir: "docs/old".to_owned(),
                current_dir: "docs/old".to_owned(),
                reason: "legacy".to_owned(),
                members: vec![dir_member.clone()],
            }],
            retained_history: Vec::new(),
        };

        let members = plan.members();
        assert_eq!(
            members,
            vec![&direct, &dir_member],
            "RemovalPlan::members must return direct files followed by directory members"
        );
    }
}
