//! A track-removal plan for an app-owned clip containing isolated audio stems.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Game,
    Chat,
    Mic,
    Mixed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Track {
    pub stream_index: u32,
    pub role: Role,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Invalid {
    DuplicateIndex,
    DuplicateRole,
    MissingStem,
    MixedNotSelectable,
}
pub fn copy_maps(
    video_index: u32,
    tracks: &[Track],
    keep: &[Role],
) -> Result<Vec<String>, Invalid> {
    for (i, track) in tracks.iter().enumerate() {
        if track.stream_index == video_index
            || tracks[..i]
                .iter()
                .any(|t| t.stream_index == track.stream_index)
        {
            return Err(Invalid::DuplicateIndex);
        }
        if tracks[..i].iter().any(|t| t.role == track.role) {
            return Err(Invalid::DuplicateRole);
        }
    }
    if keep.contains(&Role::Mixed) {
        return Err(Invalid::MixedNotSelectable);
    }
    if keep
        .iter()
        .any(|role| !tracks.iter().any(|t| t.role == *role))
    {
        return Err(Invalid::MissingStem);
    }
    let mut maps = vec![format!("0:{video_index}")];
    maps.extend(
        tracks
            .iter()
            .filter(|t| keep.contains(&t.role))
            .map(|t| format!("0:{}", t.stream_index)),
    );
    Ok(maps)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn excluding_chat_also_omits_mixed_track() {
        let t = [
            Track {
                stream_index: 1,
                role: Role::Mixed,
            },
            Track {
                stream_index: 2,
                role: Role::Game,
            },
            Track {
                stream_index: 3,
                role: Role::Chat,
            },
            Track {
                stream_index: 4,
                role: Role::Mic,
            },
        ];
        assert_eq!(
            copy_maps(0, &t, &[Role::Game, Role::Mic]).unwrap(),
            ["0:0", "0:2", "0:4"]
        );
        assert_eq!(copy_maps(0, &t, &[]).unwrap(), ["0:0"]);
        assert_eq!(
            copy_maps(0, &t, &[Role::Mixed]),
            Err(Invalid::MixedNotSelectable)
        );
    }
    #[test]
    fn refuses_missing_or_ambiguous_stems() {
        assert_eq!(copy_maps(0, &[], &[Role::Chat]), Err(Invalid::MissingStem));
        assert_eq!(
            copy_maps(
                0,
                &[Track {
                    stream_index: 0,
                    role: Role::Chat
                }],
                &[]
            ),
            Err(Invalid::DuplicateIndex)
        );
        assert_eq!(
            copy_maps(
                0,
                &[
                    Track {
                        stream_index: 1,
                        role: Role::Chat
                    },
                    Track {
                        stream_index: 2,
                        role: Role::Chat
                    }
                ],
                &[]
            ),
            Err(Invalid::DuplicateRole)
        );
    }
}
