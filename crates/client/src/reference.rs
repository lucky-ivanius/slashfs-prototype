//! Naming a Workspace, a Drive or an Agent by its ID, a unique prefix of its ID, or its Slug.
//! Names are never accepted: they are shown, and given only when something is made

use std::fmt;

/// The fewest characters of an ID that name it as a prefix
pub const MIN_PREFIX_CHARS: usize = 8;

/// The Slug of `name`: lowercase, each run of characters other than ASCII letters and digits
/// made one `-`, and `-` trimmed from both ends. `None` when nothing is left, such as for a name
/// with no Latin letters or digits
#[must_use]
pub fn slug(name: &str) -> Option<String> {
    let mut out = String::with_capacity(name.len());
    let mut gap = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            if gap && !out.is_empty() {
                out.push('-');
            }
            gap = false;
            out.push(c.to_ascii_lowercase());
        } else {
            gap = true;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// What a reference names
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Workspace,
    Drive,
    Agent,
}

impl Kind {
    /// Whether a unique prefix of an ID names it. Workspace IDs are Clerk's, so only whole
    fn takes_prefix(self) -> bool {
        !matches!(self, Self::Workspace)
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Workspace => "Workspace",
            Self::Drive => "Drive",
            Self::Agent => "Agent",
        })
    }
}

/// One thing a reference may name. `slug` is `None` when it has none, or when it is outside the
/// Workspace a Slug is looked up in, so only its ID names it
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub id: String,
    pub slug: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReferenceError {
    #[error("{reference:?} can't name a {kind}: use its ID or its Slug")]
    Invalid { kind: Kind, reference: String },
    #[error("{}", no_match(*.kind, .reference, .candidates))]
    NoMatch {
        kind: Kind,
        reference: String,
        /// The IDs of everything it could have named
        candidates: Vec<String>,
    },
    /// Several IDs start with it, or several candidates have it as their Slug
    #[error(
        "{reference:?} names {} {kind}s: {}; name one by more of its ID",
        .ids.len(),
        .ids.join(", ")
    )]
    SeveralMatches {
        kind: Kind,
        reference: String,
        ids: Vec<String>,
    },
    #[error(
        "{reference:?} is the Slug of {kind} {slug_id} and the start of the ID of {}; name it \
         by its whole ID",
        .prefix_ids.join(", ")
    )]
    SlugAndPrefix {
        kind: Kind,
        reference: String,
        slug_id: String,
        prefix_ids: Vec<String>,
    },
}

fn no_match(kind: Kind, reference: &str, candidates: &[String]) -> String {
    let short = kind.takes_prefix()
        && reference.len() < MIN_PREFIX_CHARS
        && reference.chars().all(|c| c.is_ascii_hexdigit());
    let hint = if short {
        format!("; an ID prefix needs at least {MIN_PREFIX_CHARS} characters")
    } else {
        String::new()
    };
    if candidates.is_empty() {
        return format!("no {kind} has the ID or Slug {reference:?}; there are none here{hint}");
    }
    format!("no {kind} has the ID or Slug {reference:?}{hint}")
}

/// Checks that `reference` could be an ID or a Slug at all, without looking anything up
///
/// # Errors
///
/// [`ReferenceError::Invalid`] if it is empty or has characters no ID or Slug has
pub fn check(kind: Kind, reference: &str) -> Result<(), ReferenceError> {
    let allowed =
        |c: char| c.is_ascii_alphanumeric() || c == '-' || (kind == Kind::Workspace && c == '_');
    if reference.is_empty() || !reference.chars().all(allowed) {
        return Err(ReferenceError::Invalid {
            kind,
            reference: reference.to_string(),
        });
    }
    Ok(())
}

/// Where in `candidates` the one `reference` names is: the one whose whole ID it is, whose Slug
/// it is, or, for Drives and Agents, the only one whose ID starts with it, given at least
/// [`MIN_PREFIX_CHARS`] characters. A whole ID always names its own, even if it is another's
/// Slug too. A reference that is a Slug and the start of another ID is refused, so no Slug can
/// pass for an ID, and so is a Slug several candidates have, as Drives made before Slugs may
///
/// # Errors
///
/// A [`ReferenceError`] carrying the IDs in question when nothing, or more than one thing, matches
pub fn resolve(
    kind: Kind,
    reference: &str,
    candidates: &[Candidate],
) -> Result<usize, ReferenceError> {
    let prefix = reference.to_ascii_lowercase();
    let whole = |c: &Candidate| c.id == reference || (kind.takes_prefix() && c.id == prefix);
    if let Some(named) = candidates.iter().position(whole) {
        return Ok(named);
    }
    let by_slugs: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| c.slug.as_deref() == Some(reference))
        .map(|(i, _)| i)
        .collect();
    let by_slug = match by_slugs.as_slice() {
        [] => None,
        &[one] => Some(one),
        several => {
            return Err(ReferenceError::SeveralMatches {
                kind,
                reference: reference.to_string(),
                ids: several.iter().map(|&i| candidates[i].id.clone()).collect(),
            });
        }
    };
    let by_id: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            if kind.takes_prefix() && reference.len() >= MIN_PREFIX_CHARS {
                c.id.starts_with(&prefix)
            } else {
                c.id == reference
            }
        })
        .map(|(i, _)| i)
        .collect();
    let ids = |found: &[usize]| found.iter().map(|&i| candidates[i].id.clone()).collect();
    match (by_slug, by_id.as_slice()) {
        (Some(named), others) => {
            let others: Vec<usize> = others
                .iter()
                .copied()
                .filter(|&i| candidates[i].id != candidates[named].id)
                .collect();
            if others.is_empty() {
                Ok(named)
            } else {
                Err(ReferenceError::SlugAndPrefix {
                    kind,
                    reference: reference.to_string(),
                    slug_id: candidates[named].id.clone(),
                    prefix_ids: ids(&others),
                })
            }
        }
        (None, &[one]) => Ok(one),
        (None, []) => Err(ReferenceError::NoMatch {
            kind,
            reference: reference.to_string(),
            candidates: candidates.iter().map(|c| c.id.clone()).collect(),
        }),
        (None, several) => Err(ReferenceError::SeveralMatches {
            kind,
            reference: reference.to_string(),
            ids: ids(several),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slug_is_the_name_in_lowercase_with_dashes_between_words() {
        for (name, want) in [
            ("My Docs", "my-docs"),
            ("Q3 plans (draft)", "q3-plans-draft"),
            ("  --Hello__World--  ", "hello-world"),
            ("Café menu", "caf-menu"),
            ("v2.0", "v2-0"),
            ("cafebabe", "cafebabe"),
        ] {
            assert_eq!(slug(name).as_deref(), Some(want), "{name:?}");
        }
    }

    #[test]
    fn a_name_with_no_latin_letters_or_digits_has_no_slug() {
        for name in ["", "日本語", "---", "🙂 ✨", "é"] {
            assert_eq!(slug(name), None, "{name:?}");
        }
    }

    const A: &str = "cafe0123aaaa0000";
    const B: &str = "cafe0123bbbb0000";
    const C: &str = "d00d4567cccc0000";

    fn drives() -> Vec<Candidate> {
        vec![
            Candidate {
                id: A.into(),
                slug: Some("docs".into()),
            },
            Candidate {
                id: B.into(),
                slug: None,
            },
            Candidate {
                id: C.into(),
                slug: Some("cafe0123bbbb".into()),
            },
        ]
    }

    fn resolved(reference: &str) -> Result<String, ReferenceError> {
        let drives = drives();
        resolve(Kind::Drive, reference, &drives).map(|i| drives[i].id.clone())
    }

    #[test]
    fn a_whole_id_a_slug_or_a_unique_prefix_names_one_drive() {
        assert_eq!(resolved(A).unwrap(), A);
        assert_eq!(resolved("docs").unwrap(), A);
        assert_eq!(resolved("cafe0123a").unwrap(), A);
        assert_eq!(resolved("d00d4567").unwrap(), C);
    }

    #[test]
    fn a_whole_id_names_its_own_even_when_it_is_another_ones_slug() {
        let drives = vec![
            Candidate {
                id: A.into(),
                slug: None,
            },
            Candidate {
                id: C.into(),
                slug: Some(A.into()),
            },
        ];

        assert_eq!(resolve(Kind::Drive, A, &drives), Ok(0));
    }

    #[test]
    fn a_prefix_is_matched_whatever_its_case() {
        assert_eq!(resolved("D00D4567").unwrap(), C);
    }

    #[test]
    fn a_prefix_shorter_than_eight_characters_names_nothing() {
        let err = resolved("d00d456").unwrap_err();

        assert_eq!(
            err,
            ReferenceError::NoMatch {
                kind: Kind::Drive,
                reference: "d00d456".into(),
                candidates: vec![A.into(), B.into(), C.into()],
            }
        );
        assert!(err.to_string().contains("at least 8 characters"), "{err}");
    }

    #[test]
    fn nothing_matching_lists_every_candidate_id() {
        assert_eq!(
            resolved("photos").unwrap_err(),
            ReferenceError::NoMatch {
                kind: Kind::Drive,
                reference: "photos".into(),
                candidates: vec![A.into(), B.into(), C.into()],
            }
        );
    }

    #[test]
    fn a_prefix_of_several_ids_is_refused_with_all_of_them() {
        let err = resolved("cafe0123").unwrap_err();

        assert_eq!(
            err,
            ReferenceError::SeveralMatches {
                kind: Kind::Drive,
                reference: "cafe0123".into(),
                ids: vec![A.into(), B.into()],
            }
        );
        assert!(err.to_string().contains(A) && err.to_string().contains(B));
    }

    #[test]
    fn a_slug_that_is_the_start_of_another_id_is_refused_with_both_ids() {
        let err = resolved("cafe0123bbbb").unwrap_err();

        assert_eq!(
            err,
            ReferenceError::SlugAndPrefix {
                kind: Kind::Drive,
                reference: "cafe0123bbbb".into(),
                slug_id: C.into(),
                prefix_ids: vec![B.into()],
            }
        );
    }

    #[test]
    fn a_slug_several_candidates_share_is_refused_with_all_of_them() {
        let twins = [
            Candidate {
                id: A.into(),
                slug: Some("photos".into()),
            },
            Candidate {
                id: C.into(),
                slug: Some("photos".into()),
            },
        ];

        assert_eq!(
            resolve(Kind::Drive, "photos", &twins),
            Err(ReferenceError::SeveralMatches {
                kind: Kind::Drive,
                reference: "photos".into(),
                ids: vec![A.into(), C.into()],
            })
        );
    }

    #[test]
    fn a_slug_that_is_the_start_of_its_own_id_names_it() {
        let own = [Candidate {
            id: A.into(),
            slug: Some("cafe0123".into()),
        }];

        assert_eq!(resolve(Kind::Drive, "cafe0123", &own), Ok(0));
    }

    #[test]
    fn a_workspace_is_named_by_its_whole_id_or_slug_but_never_a_prefix() {
        let workspaces = [
            Candidate {
                id: "user_abc123456789".into(),
                slug: Some("personal".into()),
            },
            Candidate {
                id: "org_xyz987654321".into(),
                slug: Some("acme".into()),
            },
        ];

        let named = |r| resolve(Kind::Workspace, r, &workspaces).map(|i| workspaces[i].id.clone());

        assert_eq!(named("personal").unwrap(), "user_abc123456789");
        assert_eq!(named("org_xyz987654321").unwrap(), "org_xyz987654321");
        assert_eq!(named("acme").unwrap(), "org_xyz987654321");
        assert!(matches!(
            named("org_xyz98765"),
            Err(ReferenceError::NoMatch { .. })
        ));
    }

    #[test]
    fn a_reference_no_id_or_slug_could_be_is_refused_before_looking() {
        for reference in ["", "../escape", "My Docs", "a/b", "docs\n"] {
            assert_eq!(
                check(Kind::Drive, reference),
                Err(ReferenceError::Invalid {
                    kind: Kind::Drive,
                    reference: reference.into()
                }),
                "{reference:?}"
            );
        }
        for reference in ["docs", "my-docs", A, "CAFE0123"] {
            assert_eq!(check(Kind::Drive, reference), Ok(()), "{reference:?}");
        }
        assert_eq!(check(Kind::Workspace, "user_abc123"), Ok(()));
    }
}
