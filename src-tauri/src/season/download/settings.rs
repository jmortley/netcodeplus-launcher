//! What the player sets for the season's game from here: what it draws with on
//! Windows, and settings taken over from UT4 4.15.
//!
//! The renderer is a choice of its own in a small file of its own. It belongs
//! to this PC, so it outlives a sign-out, a restart and an update of the game.
//! [`Downloads::begin_play`] takes it in the moment Play is accepted.
//!
//! Taking settings over has two halves with the player's yes between them
//! ([`ncp_host::season::import`]). Both ask the server first who the player is
//! and what is published, like Play, and need a game this launcher has checked
//! and neither game running. The first half writes nothing. The second one holds
//! the installation as an installation, a repair and Play do, so none of them
//! can happen meanwhile, and looks at everything again before it writes.

use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use ncp_host::season::import::{self, Category, Look, Outcome, Preview, Problem, Report, Stale};
use ncp_host::season::play::Renderer;
use ncp_host::season::site::{Receipt, Site};
use ncp_host::vault::Pending;
use ncp_manifest::season::Target;
use serde::{Deserialize, Serialize};

use super::job::{blocking, End, Job, Paces, Ticket, COMMIT_TRIES, COMMIT_WAIT};
use super::state::{Downloads, Inner, Published, Stage, World};
use super::wire::Notice;

/// Far more than the file of the choice ever has.
const MAX_CHOICE: u64 = 4096;

// ---- The renderer --------------------------------------------------------------

/// The file of the choice.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    schema: u32,
    renderer: Renderer,
}

/// What the player chose the last time. One that isn't there or makes no sense
/// is none, and nothing else depends on it.
pub(super) fn read_renderer(path: &Path) -> Renderer {
    let read = || {
        let mut bytes = Vec::new();
        let file = File::open(path).ok()?;
        file.take(MAX_CHOICE).read_to_end(&mut bytes).ok()?;
        let choice = serde_json::from_slice::<Choice>(&bytes).ok()?;
        (choice.schema == 1).then_some(choice.renderer)
    };
    read().unwrap_or_default()
}

fn write_renderer(path: &Path, renderer: Renderer) -> Option<Pending> {
    let choice = Choice {
        schema: 1,
        renderer,
    };
    let bytes = serde_json::to_vec(&choice).ok()?;
    fs::create_dir_all(path.parent()?).ok()?;
    Pending::write(path, &bytes).ok()
}

// ---- What the page is told -----------------------------------------------------

/// What there is to see of taking settings over.
pub(super) enum Import {
    /// What could be taken over. Nothing was written.
    Shown(Arc<Preview>),
    Done(Report),
}

/// How taking settings over went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportedView {
    pub outcomes: Vec<(Category, Outcome)>,
    /// The folder with the copies of what was replaced, to be shown.
    pub backup: Option<String>,
    pub problem: Option<Problem>,
}

/// What the page is told about it. There is nothing out of a file in here but
/// names from a fixed list ([`ncp_host::season::import::Findings`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportView {
    /// What could be taken over. Empty when it is done.
    pub looks: Vec<Look>,
    pub done: Option<ImportedView>,
}

impl Import {
    pub(super) fn view(&self) -> ImportView {
        match self {
            Self::Shown(preview) => ImportView {
                looks: preview.looks.clone(),
                done: None,
            },
            Self::Done(report) => ImportView {
                looks: Vec::new(),
                done: Some(ImportedView {
                    outcomes: report.outcomes.clone(),
                    backup: report.backup.as_ref().map(|at| at.display().to_string()),
                    problem: report.problem,
                }),
            },
        }
    }
}

impl Inner {
    /// Something of `ticket` for the page, until the next job.
    fn show_import(&mut self, ticket: &Ticket, import: Import) {
        self.import = Some((ticket.job, import));
        self.enter(self.settled());
    }
}

impl<W: World> Downloads<W> {
    /// Keep the player's choice. What is shown and used stays the one before if
    /// it can't be written. May take a moment.
    pub(super) fn set_renderer(&self, renderer: Renderer) {
        let Some(place) = self.place.as_ref().filter(|_| self.has_renderers()) else {
            return;
        };
        if !self.view().can_set_renderer {
            return;
        }
        let pending = write_renderer(&place.prefs, renderer);
        for tries in 1.. {
            let done = self.change_settled(|inner| {
                let saved = pending
                    .as_ref()
                    .is_some_and(|pending| pending.commit_now().is_ok());
                if !saved && pending.is_some() && tries < COMMIT_TRIES {
                    return false;
                }
                if saved {
                    inner.renderer = renderer;
                    if inner.notice == Some(Notice::RendererUnsaved) {
                        inner.notice = None;
                    }
                } else {
                    inner.notice = Some(Notice::RendererUnsaved);
                    inner.details.clear();
                }
                true
            });
            // A job has begun, or nobody is signed in any more.
            if done != Some(false) {
                return;
            }
            thread::sleep(COMMIT_WAIT);
        }
    }

    /// Only the game for Windows can draw with more than one thing.
    pub(super) fn has_renderers(&self) -> bool {
        self.rules.target == Some(Target::Windows)
    }

    // ---- Settings from UT4 4.15 ---------------------------------------------

    /// See what could be taken over.
    pub(super) fn begin_preview(&self) -> Option<Job> {
        self.begin_with_installed(|inner| inner.can_play())
            .map(Job::Preview)
    }

    /// Take `chosen` over, as it is shown right now.
    pub(super) fn begin_import(&self, chosen: &[Category]) -> Option<Job> {
        let mut shown = None;
        let ticket = self.begin_with_installed(|inner| {
            shown = match inner.import() {
                Some(Import::Shown(preview)) => Some(preview.clone()),
                _ => None,
            };
            let yes = inner.can_play() && shown.is_some() && !chosen.is_empty();
            if yes {
                // It stays on the page, also if this job can't go on.
                if let Some((job, _)) = &mut inner.import {
                    *job += 1;
                }
            }
            yes
        })?;
        Some(Job::Import(ticket, shown?, chosen.to_vec()))
    }

    /// Put away what is shown.
    pub(super) fn close_import(&self) {
        let _ = self.begin(|inner, _| {
            let yes = !inner.is_busy() && inner.import().is_some();
            if yes {
                inner.notice = None;
            }
            yes
        });
    }

    /// Where the season's game has its settings, if it is the one in `receipt`
    /// that is there and neither game runs.
    fn closed(
        &self,
        site: &Site,
        published: &Published,
        receipt: &Receipt,
    ) -> Result<PathBuf, End> {
        if site.look().as_ref() != Some(receipt) {
            return Err(Notice::Gone.into());
        }
        let env = &self.season.env;
        if env.is_running(&site.root()) || env.classic_is_running() {
            return Err(Notice::GamesRunning.into());
        }
        let (_, _, version) = published.package().ok_or(Notice::NoTarget)?;
        self.profile(version)
    }

    pub(super) async fn preview(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
    ) -> Result<(), End> {
        let found = self
            .ask_for_checked(ticket, paces, Stage::Comparing)
            .await?;
        let Some((published, receipt)) = found else {
            return Ok(());
        };
        let this = self.clone();
        let preview = blocking(move || {
            // Without holding the installation: that would make files.
            let (site, fine) = this.site()?;
            fine?;
            let profile = this.closed(&site, &published, &receipt)?;
            let classic = this.season.env.classic_saved();
            Ok::<_, End>(import::look(classic.as_deref(), &profile))
        })
        .await??;
        self.step(ticket, |inner| {
            inner.show_import(ticket, Import::Shown(Arc::new(preview)));
        })
    }

    pub(super) async fn import(
        self: &Arc<Self>,
        ticket: &Ticket,
        paces: &mut Paces,
        shown: &Arc<Preview>,
        chosen: &[Category],
    ) -> Result<(), End> {
        let found = self
            .ask_for_checked(ticket, paces, Stage::Importing)
            .await?;
        let Some((published, receipt)) = found else {
            return Ok(());
        };
        let (this, own) = (self.clone(), ticket.clone());
        let (shown, chosen) = (shown.clone(), chosen.to_vec());
        let done = blocking(move || {
            let work = this.take_site()?;
            let profile = this.closed(work.site(), &published, &receipt)?;
            let classic = this.season.env.classic_saved();
            let classic = classic.as_deref();
            // The last moment to be signed out. From here on it is all or
            // nothing, whatever happens to the session.
            this.current(&own)?;
            let done = import::apply(classic, &profile, &shown, &chosen)
                .map_err(|Stale| import::look(classic, &profile));
            drop(work);
            Ok::<_, End>(done)
        })
        .await??;
        self.step(ticket, |inner| {
            let import = match done {
                Ok(report) => Import::Done(report),
                Err(now) => {
                    inner.notice = Some(Notice::ImportChanged);
                    Import::Shown(Arc::new(now))
                }
            };
            inner.show_import(ticket, import);
        })
    }
}
