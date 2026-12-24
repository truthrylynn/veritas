//! 100% Pure Rust Native GPU Desktop Application (`veritas-desktop`) using `eframe`/`egui` (L4).
//!
//! Zero WebView, zero HTML/CSS, zero Node/Electron — native GPU-rendered desktop window
//! directly calling Veritas L1/L2/L3 domain APIs with Precision Monochrome + Semantic Signal design.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Margin, Pos2, Rect, RichText, Stroke, Vec2,
};

use crate::agent::AgentRegistry;
use crate::approval::ApprovalDecisionKind;
use crate::bootstrap::{CompanyPreset, bootstrap_company};
use crate::briefing::{
    ApprovalDossierItem, RunBriefing, build_run_briefing, collect_pending_approvals,
};
use crate::budget::{BudgetLedger, DepartmentSpendSummary};
use crate::cancel::CancelToken;
use crate::eval::{EvalStore, RoleScorecard};
use crate::model::{RunState, RunStatus};
use crate::orchestrator::{Orchestrator, ResumeOptions};
use crate::prompt_coach::{
    CompiledPrompt, PromptAnalysis, PromptRefinementInput, analyze_prompt, compile_prompt,
};
use crate::store::RunStore;
use crate::work_order::{WorkOrder, WorkOrderStore};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopView {
    Overview,
    Approvals,
    Runs,
    PromptCoach,
    OrgSetup,
}

impl DesktopView {
    fn title(&self) -> &'static str {
        match self {
            Self::Overview => "Executive Overview",
            Self::Approvals => "3-Tier CFF Approval Inbox",
            Self::Runs => "Runs & Native GPU DAG",
            Self::PromptCoach => "1-Turn Prompt Coach & WorkOrders",
            Self::OrgSetup => "Company Bootstrap & Governance",
        }
    }

    fn nav_label(&self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Approvals => "Approvals",
            Self::Runs => "Runs & DAG",
            Self::PromptCoach => "Prompt Coach",
            Self::OrgSetup => "Org & Setup",
        }
    }
}

#[derive(Clone, Copy)]
struct Palette {
    bg_0: Color32,
    bg_1: Color32,
    bg_2: Color32,
    border: Color32,
    text_0: Color32,
    text_1: Color32,
    accent: Color32,
    ok: Color32,
    warn: Color32,
    err: Color32,
}

impl Palette {
    fn dark() -> Self {
        Self {
            bg_0: Color32::from_rgb(8, 9, 10),
            bg_1: Color32::from_rgb(15, 17, 21),
            bg_2: Color32::from_rgb(22, 25, 32),
            border: Color32::from_rgb(40, 46, 58),
            text_0: Color32::from_rgb(243, 245, 249),
            text_1: Color32::from_rgb(161, 169, 184),
            accent: Color32::from_rgb(94, 106, 210),
            ok: Color32::from_rgb(52, 211, 153),
            warn: Color32::from_rgb(251, 191, 36),
            err: Color32::from_rgb(248, 113, 113),
        }
    }

    fn light() -> Self {
        Self {
            bg_0: Color32::from_rgb(248, 249, 251),
            bg_1: Color32::from_rgb(255, 255, 255),
            bg_2: Color32::from_rgb(241, 243, 247),
            border: Color32::from_rgb(214, 220, 232),
            text_0: Color32::from_rgb(15, 23, 42),
            text_1: Color32::from_rgb(71, 85, 105),
            accent: Color32::from_rgb(79, 70, 229),
            ok: Color32::from_rgb(5, 150, 105),
            warn: Color32::from_rgb(217, 119, 6),
            err: Color32::from_rgb(220, 38, 38),
        }
    }
}

#[derive(Default)]
struct ApprovalFormState {
    actor: String,
    comment: String,
}

pub struct VeritasDesktopApp {
    pub state_dir: PathBuf,
    store: Arc<RunStore>,
    orchestrator: Arc<Orchestrator>,
    rt: tokio::runtime::Runtime,

    pub active_view: DesktopView,
    pub dark_mode: bool,
    pub banner: Option<(String, bool)>,

    // Live cached telemetry
    pub runs: Vec<RunState>,
    pub pending_approvals: Vec<ApprovalDossierItem>,
    pub work_orders: Vec<WorkOrder>,
    pub departments: BTreeMap<String, DepartmentSpendSummary>,
    pub scorecards: Vec<RoleScorecard>,
    pub selected_run_id: Option<String>,
    pub selected_briefing: Option<RunBriefing>,

    // Approval form states keyed by "<run_id>::<gate_id>"
    approval_forms: BTreeMap<String, ApprovalFormState>,

    // Prompt Coach state
    pub prompt_input: String,
    pub prompt_analysis: Option<PromptAnalysis>,
    pub compiled_prompt: Option<CompiledPrompt>,

    // Bootstrap wizard state
    pub boot_dir: String,
    pub boot_name: String,
    pub boot_preset: CompanyPreset,
    pub boot_output: Option<String>,
}

impl VeritasDesktopApp {
    pub fn new(state_dir: PathBuf) -> Self {
        let store = Arc::new(RunStore::new(state_dir.clone()));
        let orchestrator = Arc::new(Orchestrator::new(
            Arc::new(AgentRegistry::with_defaults()),
            store.clone(),
        ));
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let mut app = Self {
            state_dir,
            store,
            orchestrator,
            rt,
            active_view: DesktopView::Overview,
            dark_mode: true,
            banner: None,
            runs: Vec::new(),
            pending_approvals: Vec::new(),
            work_orders: Vec::new(),
            departments: BTreeMap::new(),
            scorecards: Vec::new(),
            selected_run_id: None,
            selected_briefing: None,
            approval_forms: BTreeMap::new(),
            prompt_input: String::new(),
            prompt_analysis: None,
            compiled_prompt: None,
            boot_dir: "./veritas-company".to_string(),
            boot_name: "Veritas Ops".to_string(),
            boot_preset: CompanyPreset::OpsTeam,
            boot_output: None,
        };
        app.refresh_data();
        app
    }

    pub fn refresh_data(&mut self) {
        self.runs = self.store.list_runs(None, 50).unwrap_or_default();
        self.pending_approvals = collect_pending_approvals(&self.store).unwrap_or_default();
        self.work_orders = WorkOrderStore::new(&self.state_dir)
            .list()
            .unwrap_or_default();
        self.departments = BudgetLedger::new(&self.state_dir)
            .summarize_current_month(Utc::now())
            .unwrap_or_default();
        self.scorecards = EvalStore::new(&self.state_dir)
            .scorecards()
            .unwrap_or_default();

        if let Some(ref rid) = self.selected_run_id {
            self.selected_briefing = build_run_briefing(&self.store, rid).ok();
        } else if let Some(first) = self.runs.first() {
            self.selected_run_id = Some(first.run_id.clone());
            self.selected_briefing = build_run_briefing(&self.store, &first.run_id).ok();
        }
    }

    pub fn submit_approval(
        &mut self,
        item: &ApprovalDossierItem,
        decision: ApprovalDecisionKind,
        actor: &str,
        comment: &str,
    ) -> Result<(), String> {
        let actor = actor.trim();
        let comment = comment.trim();
        if actor.is_empty() {
            return Err("Approver identity (--by) is required.".into());
        }
        if decision == ApprovalDecisionKind::Approved
            && item.requires_packet_hash
            && comment.is_empty()
        {
            return Err("Tier 2 / High-Risk approval requires a non-empty review comment.".into());
        }
        let comment_opt = if comment.is_empty() {
            None
        } else {
            Some(comment.to_string())
        };
        self.orchestrator
            .decide_approval_with_hash(
                &item.run_id,
                &item.gate_id,
                actor,
                decision,
                comment_opt,
                Some(item.packet_hash_short.as_str()),
            )
            .map_err(|e| e.to_string())?;
        self.refresh_data();
        Ok(())
    }

    pub fn resume_selected_run(&mut self) {
        let Some(run_id) = self.selected_run_id.clone() else {
            return;
        };
        let orch = self.orchestrator.clone();
        let res = self.rt.block_on(async move {
            orch.resume(&run_id, ResumeOptions::default(), CancelToken::new(), None)
                .await
        });
        match res {
            Ok(st) => {
                let _ = WorkOrderStore::new(&self.state_dir).sync_from_run(&st.run_id, st.status);
                self.banner = Some((
                    format!("Resumed run '{}' -> {}", st.run_id, st.status.as_str()),
                    true,
                ));
                self.refresh_data();
            }
            Err(e) => {
                self.banner = Some((format!("Resume failed: {e}"), false));
            }
        }
    }

    pub fn run_prompt_analyze(&mut self) {
        self.prompt_analysis = Some(analyze_prompt(&self.prompt_input));
    }

    pub fn run_prompt_compile(&mut self) {
        let compiled = compile_prompt(&PromptRefinementInput {
            raw_prompt: self.prompt_input.clone(),
            ..Default::default()
        });
        self.prompt_analysis = Some(compiled.analysis_after.clone());
        self.compiled_prompt = Some(compiled);
    }

    pub fn run_bootstrap(&mut self) {
        match bootstrap_company(
            PathBuf::from(self.boot_dir.trim()).as_path(),
            self.boot_preset,
            Some(self.boot_name.trim()),
            false,
        ) {
            Ok(res) => {
                self.boot_output = Some(
                    res.files
                        .iter()
                        .map(|p| format!("OK  {}", p.display()))
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
                self.banner = Some((
                    format!(
                        "Bootstrapped validated Company OS in {}",
                        res.output_dir.display()
                    ),
                    true,
                ));
            }
            Err(e) => {
                self.banner = Some((format!("Bootstrap failed: {e}"), false));
            }
        }
    }

    fn palette(&self) -> Palette {
        if self.dark_mode {
            Palette::dark()
        } else {
            Palette::light()
        }
    }

    fn apply_visuals(&self, ctx: &egui::Context) {
        let p = self.palette();
        let mut visuals = if self.dark_mode {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.panel_fill = p.bg_0;
        visuals.window_fill = p.bg_1;
        visuals.faint_bg_color = p.bg_2;
        visuals.widgets.noninteractive.bg_fill = p.bg_1;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text_0);
        visuals.widgets.inactive.bg_fill = p.bg_2;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.accent);
        visuals.selection.bg_fill = p.accent;
        ctx.set_visuals(visuals);
    }

    fn status_color(&self, status: &str) -> Color32 {
        let p = self.palette();
        match status {
            "succeeded" | "approved" | "completed" => p.ok,
            "waiting_approval" | "pending" => p.warn,
            "failed" | "rejected" | "expired" => p.err,
            _ => p.accent,
        }
    }

    fn render_sidebar(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        egui::SidePanel::left("veritas_sidebar")
            .resizable(false)
            .exact_width(210.0)
            .frame(
                egui::Frame::NONE
                    .fill(p.bg_1)
                    .inner_margin(Margin::same(14))
                    .stroke(Stroke::new(1.0_f32, p.border)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 4.5, p.accent);
                    ui.label(
                        RichText::new("Veritas OS")
                            .strong()
                            .size(16.0)
                            .color(p.text_0),
                    );
                });
                ui.label(
                    RichText::new("Pure Rust Desktop")
                        .size(11.0)
                        .color(p.text_1),
                );
                ui.add_space(16.0);

                for view in [
                    DesktopView::Overview,
                    DesktopView::Approvals,
                    DesktopView::Runs,
                    DesktopView::PromptCoach,
                    DesktopView::OrgSetup,
                ] {
                    let active = self.active_view == view;
                    let mut label = view.nav_label().to_string();
                    if view == DesktopView::Approvals && !self.pending_approvals.is_empty() {
                        label = format!("{label} ({})", self.pending_approvals.len());
                    }
                    let btn = egui::Button::new(RichText::new(label).size(13.5).color(if active {
                        p.text_0
                    } else {
                        p.text_1
                    }))
                    .fill(if active { p.bg_2 } else { Color32::TRANSPARENT })
                    .stroke(if active {
                        Stroke::new(1.0_f32, p.border)
                    } else {
                        Stroke::NONE
                    })
                    .corner_radius(CornerRadius::same(7))
                    .min_size(Vec2::new(ui.available_width(), 32.0));

                    if ui.add(btn).clicked() {
                        self.active_view = view;
                    }
                    ui.add_space(4.0);
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.horizontal(|ui| {
                        let theme_label = if self.dark_mode { "Light" } else { "Dark" };
                        if ui.button(theme_label).clicked() {
                            self.dark_mode = !self.dark_mode;
                        }
                        if ui.button("Refresh").clicked() {
                            self.banner = None;
                            self.refresh_data();
                        }
                    });
                });
            });
    }

    fn render_overview(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        let total = self.runs.len();
        let succeeded = self
            .runs
            .iter()
            .filter(|r| r.status == RunStatus::Succeeded)
            .count();
        let pending = self.pending_approvals.len();
        let monthly_burn: f64 = self.departments.values().map(|d| d.monthly_spent_usd).sum();

        ui.columns(4, |cols| {
            let kpis = [
                ("Total Runs", total.to_string(), p.text_0),
                ("Succeeded", succeeded.to_string(), p.ok),
                (
                    "Pending Approvals",
                    pending.to_string(),
                    if pending > 0 { p.warn } else { p.text_0 },
                ),
                ("Monthly Burn", format!("${monthly_burn:.4}"), p.accent),
            ];
            for (col, (label, val, color)) in cols.iter_mut().zip(kpis) {
                render_card(p, col, |ui| {
                    ui.label(RichText::new(label).size(12.0).color(p.text_1));
                    ui.add_space(4.0);
                    ui.label(RichText::new(val).strong().size(22.0).color(color));
                });
            }
        });

        ui.add_space(12.0);
        let mut goto_approvals = false;
        let mut select_run: Option<String> = None;

        ui.columns(2, |cols| {
            render_card(p, &mut cols[0], |ui| {
                ui.label(RichText::new("Pending Approvals").strong().size(14.0));
                ui.separator();
                if self.pending_approvals.is_empty() {
                    ui.label(RichText::new("No pending approval gates.").color(p.text_1));
                } else {
                    for a in &self.pending_approvals {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{} / {}", a.workflow_name, a.gate_id))
                                    .strong(),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "quorum {}/{}",
                                    a.approvals_received, a.required_quorum
                                ))
                                .color(p.warn),
                            );
                        });
                        ui.label(RichText::new(&a.summary).size(12.0).color(p.text_1));
                        if ui.small_button("Open in Inbox").clicked() {
                            goto_approvals = true;
                        }
                        ui.add_space(6.0);
                    }
                }
            });

            render_card(p, &mut cols[1], |ui| {
                ui.label(RichText::new("Recent Runs").strong().size(14.0));
                ui.separator();
                if self.runs.is_empty() {
                    ui.label(RichText::new("No runs recorded yet.").color(p.text_1));
                } else {
                    for r in self.runs.iter().take(8) {
                        ui.horizontal(|ui| {
                            let color = self.status_color(r.status.as_str());
                            ui.label(RichText::new("●").color(color));
                            if ui
                                .link(format!("{}  ({})", r.workflow_name, r.run_id))
                                .clicked()
                            {
                                select_run = Some(r.run_id.clone());
                            }
                        });
                    }
                }
            });
        });

        if goto_approvals {
            self.active_view = DesktopView::Approvals;
        }
        if let Some(rid) = select_run {
            self.selected_run_id = Some(rid.clone());
            self.selected_briefing = build_run_briefing(&self.store, &rid).ok();
            self.active_view = DesktopView::Runs;
        }
    }

    fn render_approvals(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        let items = self.pending_approvals.clone();
        if items.is_empty() {
            render_card(p, ui, |ui| {
                ui.label(RichText::new("All approval gates are clear.").color(p.text_1));
            });
            return;
        }

        for item in &items {
            let key = format!("{}::{}", item.run_id, item.gate_id);
            let form = self.approval_forms.entry(key).or_default();
            let mut action: Option<ApprovalDecisionKind> = None;

            egui::Frame::NONE
                .fill(p.bg_1)
                .stroke(Stroke::new(1.0_f32, p.border))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{} · {}", item.workflow_name, item.gate_id))
                                .strong()
                                .size(14.5),
                        );
                        ui.label(
                            RichText::new(format!("hash:{}", item.packet_hash_short))
                                .monospace()
                                .color(p.warn),
                        );
                    });
                    ui.label(
                        RichText::new(format!(
                            "Run: {}  ·  Approvers: {}",
                            item.run_id,
                            item.approver_groups.join(", ")
                        ))
                        .size(12.0)
                        .color(p.text_1),
                    );
                    ui.label(&item.summary);
                    ui.add_space(6.0);

                    ui.horizontal(|ui| {
                        ui.label("Approver:");
                        ui.text_edit_singleline(&mut form.actor);
                    });
                    ui.horizontal(|ui| {
                        let lbl = if item.requires_packet_hash {
                            "Comment (Required Tier 2):"
                        } else {
                            "Comment (Optional):"
                        };
                        ui.label(lbl);
                        ui.text_edit_singleline(&mut form.comment);
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Approve (TOCTOU Verified)").clicked() {
                            action = Some(ApprovalDecisionKind::Approved);
                        }
                        if ui.button("Reject").clicked() {
                            action = Some(ApprovalDecisionKind::Rejected);
                        }
                    });
                });

            if let Some(dec) = action {
                let actor = form.actor.clone();
                let comment = form.comment.clone();
                match self.submit_approval(item, dec, &actor, &comment) {
                    Ok(()) => {
                        self.banner =
                            Some((format!("Gate '{}' -> {}", item.gate_id, dec.as_str()), true));
                    }
                    Err(e) => {
                        self.banner = Some((format!("Approval blocked: {e}"), false));
                    }
                }
            }
            ui.add_space(8.0);
        }
    }

    fn render_native_dag(&self, ui: &mut egui::Ui, briefing: &RunBriefing) {
        let p = self.palette();
        let node_w = 156.0;
        let node_h = 56.0;
        let gap = 26.0;
        let total_w = (briefing.tasks.len() as f32 * (node_w + gap) + 24.0).max(400.0);

        egui::ScrollArea::horizontal().show(ui, |ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(total_w, 90.0), egui::Sense::hover());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, CornerRadius::same(8), p.bg_0);

            for (i, t) in briefing.tasks.iter().enumerate() {
                let x = rect.min.x + 12.0 + (i as f32) * (node_w + gap);
                let y = rect.min.y + 16.0;
                let node_rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(node_w, node_h));

                if i > 0 {
                    let from = Pos2::new(x - gap, y + node_h / 2.0);
                    let to = Pos2::new(x, y + node_h / 2.0);
                    painter.line_segment([from, to], Stroke::new(1.5_f32, p.border));
                }

                let color = self.status_color(&t.status);
                painter.rect(
                    node_rect,
                    CornerRadius::same(8),
                    p.bg_2,
                    Stroke::new(1.5_f32, color),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    Pos2::new(x + 10.0, y + 18.0),
                    egui::Align2::LEFT_CENTER,
                    t.task_id.chars().take(18).collect::<String>(),
                    FontId::proportional(12.5),
                    p.text_0,
                );
                let dur = t
                    .duration_ms
                    .map(|d| format!(" · {d}ms"))
                    .unwrap_or_default();
                painter.text(
                    Pos2::new(x + 10.0, y + 38.0),
                    egui::Align2::LEFT_CENTER,
                    format!("{}{dur}", t.status),
                    FontId::monospace(10.5),
                    color,
                );
            }
        });
    }

    fn render_runs(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        let mut newly_selected: Option<String> = None;
        let mut do_resume = false;

        ui.columns(2, |cols| {
            render_card(p, &mut cols[0], |ui| {
                ui.label(RichText::new("Execution Runs").strong().size(14.0));
                ui.separator();
                if self.runs.is_empty() {
                    ui.label(RichText::new("No runs found.").color(p.text_1));
                } else {
                    for r in &self.runs {
                        let selected = self.selected_run_id.as_deref() == Some(r.run_id.as_str());
                        let label = format!("{}  [{}]", r.workflow_name, r.status.as_str());
                        if ui.selectable_label(selected, label).clicked() {
                            newly_selected = Some(r.run_id.clone());
                        }
                    }
                }
            });

            render_card(p, &mut cols[1], |ui| {
                if let Some(ref b) = self.selected_briefing {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{} ({})", b.workflow_name, b.run_id))
                                .strong()
                                .size(14.0),
                        );
                        if b.status != "succeeded" && ui.button("Resume Run").clicked() {
                            do_resume = true;
                        }
                    });
                    ui.separator();
                    self.render_native_dag(ui, b);
                    ui.add_space(8.0);
                    ui.label(format!(
                        "Status: {}  ·  Progress: {}% ({}/{})  ·  Run Cost: ${:.4}",
                        b.status, b.progress_pct, b.tasks_succeeded, b.tasks_total, b.run_cost_usd
                    ));
                    if let (Some(bt), Some(bd)) = (&b.bottleneck_task_id, b.bottleneck_duration_ms)
                    {
                        ui.label(
                            RichText::new(format!("Critical Path Bottleneck: {bt} ({bd}ms)"))
                                .color(p.warn),
                        );
                    }
                    ui.label(
                        RichText::new(format!("Next Action: {}", b.next_action)).color(p.text_1),
                    );
                    if !b.artifacts.is_empty() {
                        ui.add_space(6.0);
                        ui.label(RichText::new("Artifacts (SHA-256)").strong());
                        for a in &b.artifacts {
                            ui.label(
                                RichText::new(format!(
                                    "• {} ({}B) sha256={}",
                                    a.name,
                                    a.size_bytes,
                                    &a.sha256[..12.min(a.sha256.len())]
                                ))
                                .monospace()
                                .size(12.0),
                            );
                        }
                    }
                } else {
                    ui.label(
                        RichText::new("Select a run to inspect its DAG and briefing.")
                            .color(p.text_1),
                    );
                }
            });
        });

        if let Some(rid) = newly_selected {
            self.selected_run_id = Some(rid.clone());
            self.selected_briefing = build_run_briefing(&self.store, &rid).ok();
        }
        if do_resume {
            self.resume_selected_run();
        }
    }

    fn render_prompt_coach(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        let mut do_analyze = false;
        let mut do_compile = false;

        ui.columns(2, |cols| {
            render_card(p, &mut cols[0], |ui| {
                ui.label(
                    RichText::new("1-Turn Prompt Coach Studio")
                        .strong()
                        .size(14.0),
                );
                ui.label(
                    RichText::new("6-Dimension Rubric · Zero-Cost L1 · OWASP LLM01 Guard")
                        .size(12.0)
                        .color(p.text_1),
                );
                ui.add_space(6.0);
                ui.add(
                    egui::TextEdit::multiline(&mut self.prompt_input)
                        .desired_rows(6)
                        .desired_width(f32::INFINITY)
                        .hint_text("작업 요청을 입력하세요..."),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Analyze (6-Dim)").clicked() {
                        do_analyze = true;
                    }
                    if ui.button("Compile Contract").clicked() {
                        do_compile = true;
                    }
                });

                if let Some(ref a) = self.prompt_analysis
                    && !a.clarifying_questions.is_empty()
                {
                    ui.add_space(8.0);
                    ui.label(RichText::new("Clarifying Questions (max 3)").strong());
                    for q in &a.clarifying_questions {
                        ui.label(format!("• [{}] {}", q.id, q.question));
                        ui.label(
                            RichText::new(format!("  Default: {}", q.recommended_default))
                                .size(11.5)
                                .color(p.text_1),
                        );
                    }
                }
            });

            render_card(p, &mut cols[1], |ui| {
                ui.label(
                    RichText::new("Quality Score & Compiled Contract")
                        .strong()
                        .size(14.0),
                );
                ui.separator();
                if let Some(ref a) = self.prompt_analysis {
                    let color = if a.ready_to_execute { p.ok } else { p.warn };
                    ui.label(
                        RichText::new(format!("Score: {}/100 (Grade {})", a.score, a.grade))
                            .strong()
                            .size(16.0)
                            .color(color),
                    );
                    if !a.injection_warnings.is_empty() {
                        ui.label(
                            RichText::new(format!(
                                "OWASP LLM01 Warning: {}",
                                a.injection_warnings.join(", ")
                            ))
                            .color(p.err),
                        );
                    }
                    for d in &a.dimensions {
                        ui.horizontal(|ui| {
                            let mark = if d.present { "PASS" } else { "MISS" };
                            ui.label(
                                RichText::new(format!("[{mark}]"))
                                    .monospace()
                                    .color(if d.present { p.ok } else { p.warn }),
                            );
                            ui.label(format!(
                                "{} ({}/{})",
                                d.dimension.label(),
                                d.score,
                                d.max_score
                            ));
                        });
                    }
                }
                if let Some(ref c) = self.compiled_prompt {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(format!(
                            "Explicit: {}/100  ·  Contract Coverage: {}/100  ·  Auto-Defaults: {}",
                            c.user_explicit_score,
                            c.contract_coverage_score,
                            c.applied_defaults.len()
                        ))
                        .size(12.0)
                        .color(p.accent),
                    );
                    egui::ScrollArea::vertical()
                        .max_height(240.0)
                        .show(ui, |ui| {
                            ui.label(RichText::new(&c.structured_prompt).monospace().size(11.5));
                        });
                }
            });
        });

        if do_analyze {
            self.run_prompt_analyze();
        }
        if do_compile {
            self.run_prompt_compile();
        }

        ui.add_space(12.0);
        render_card(p, ui, |ui| {
            ui.label(
                RichText::new(format!("WorkOrders ({})", self.work_orders.len()))
                    .strong()
                    .size(14.0),
            );
            ui.separator();
            if self.work_orders.is_empty() {
                ui.label(RichText::new("No WorkOrders recorded.").color(p.text_1));
            } else {
                for wo in &self.work_orders {
                    ui.label(format!(
                        "• {} [{}] — {}  (sop={})",
                        wo.ticket_id,
                        wo.status.as_str(),
                        wo.title,
                        wo.sop_path.display()
                    ));
                }
            }
        });
    }

    fn render_org_setup(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        let mut do_bootstrap = false;

        ui.columns(2, |cols| {
            render_card(p, &mut cols[0], |ui| {
                ui.label(
                    RichText::new("Company Bootstrap Wizard")
                        .strong()
                        .size(14.0),
                );
                ui.separator();
                ui.label("Target Directory");
                ui.text_edit_singleline(&mut self.boot_dir);
                ui.label("Company Name");
                ui.text_edit_singleline(&mut self.boot_name);
                ui.label("Preset");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.boot_preset, CompanyPreset::Startup, "startup");
                    ui.selectable_value(&mut self.boot_preset, CompanyPreset::OpsTeam, "ops-team");
                    ui.selectable_value(
                        &mut self.boot_preset,
                        CompanyPreset::Engineering,
                        "engineering",
                    );
                });
                ui.add_space(6.0);
                if ui.button("Bootstrap Company").clicked() {
                    do_bootstrap = true;
                }
                if let Some(ref out) = self.boot_output {
                    ui.add_space(6.0);
                    ui.label(RichText::new(out).monospace().size(11.5).color(p.ok));
                }
            });

            render_card(p, &mut cols[1], |ui| {
                ui.label(
                    RichText::new("FinOps & Role Scorecards")
                        .strong()
                        .size(14.0),
                );
                ui.separator();
                if self.departments.is_empty() {
                    ui.label(
                        RichText::new("No monthly FinOps ledger entries yet.").color(p.text_1),
                    );
                } else {
                    for (dept, s) in &self.departments {
                        ui.label(
                            RichText::new(format!(
                                "{dept}  monthly=${:.4}  daily=${:.4}",
                                s.monthly_spent_usd, s.daily_spent_usd
                            ))
                            .monospace(),
                        );
                    }
                }
                ui.add_space(8.0);
                for c in &self.scorecards {
                    ui.label(
                        RichText::new(format!(
                            "Role {}  tasks={}  completion={:.0}%  avg_score={:.1}",
                            c.role_id,
                            c.total_tasks,
                            c.completion_rate * 100.0,
                            c.avg_score
                        ))
                        .monospace()
                        .size(12.0),
                    );
                }
            });
        });

        if do_bootstrap {
            self.run_bootstrap();
        }
    }
}

impl eframe::App for VeritasDesktopApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.apply_visuals(ctx);
        self.render_sidebar(ctx);

        let p = self.palette();
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(p.bg_0)
                    .inner_margin(Margin::same(20)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(self.active_view.title())
                            .strong()
                            .size(18.0)
                            .color(p.text_0),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(self.state_dir.display().to_string())
                                .monospace()
                                .size(11.5)
                                .color(p.text_1),
                        );
                    });
                });
                ui.add_space(8.0);

                if let Some((msg, ok)) = self.banner.clone() {
                    let color = if ok { p.ok } else { p.err };
                    egui::Frame::NONE
                        .fill(p.bg_2)
                        .stroke(Stroke::new(1.0_f32, color))
                        .corner_radius(CornerRadius::same(7))
                        .inner_margin(Margin::same(8))
                        .show(ui, |ui| {
                            ui.label(RichText::new(msg).color(color));
                        });
                    ui.add_space(8.0);
                }

                egui::ScrollArea::vertical().show(ui, |ui| match self.active_view {
                    DesktopView::Overview => self.render_overview(ui),
                    DesktopView::Approvals => self.render_approvals(ui),
                    DesktopView::Runs => self.render_runs(ui),
                    DesktopView::PromptCoach => self.render_prompt_coach(ui),
                    DesktopView::OrgSetup => self.render_org_setup(ui),
                });
            });
    }
}

/// Renders a precision hairline card frame.
fn render_card(p: Palette, ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(p.bg_1)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, add_contents);
}

/// Loads macOS Korean system font (`AppleSDGothicNeo.ttc`) if available so Korean UI renders crisply.
fn configure_fonts(ctx: &egui::Context) {
    let candidates = [
        "/System/Library/Fonts/AppleSDGothicNeo.ttc",
        "/System/Library/Fonts/Supplemental/AppleGothic.ttf",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "macos_kr".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            if let Some(prop) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                prop.push("macos_kr".to_owned());
            }
            if let Some(mono) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                mono.push("macos_kr".to_owned());
            }
            ctx.set_fonts(fonts);
            break;
        }
    }
}

/// Launches the native GPU-rendered Veritas desktop window.
pub fn run_desktop(state_dir: PathBuf) -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Veritas — Company OS")
            .with_inner_size([1240.0, 800.0])
            .with_min_inner_size([860.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Veritas — Company OS",
        options,
        Box::new(move |cc| {
            configure_fonts(&cc.egui_ctx);
            Ok(Box::new(VeritasDesktopApp::new(state_dir)))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_app_state_prompt_coach_and_bootstrap_work_headless() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = VeritasDesktopApp::new(tmp.path().join(".veritas"));
        assert_eq!(app.active_view, DesktopView::Overview);

        // Prompt Coach
        app.prompt_input = "적당히 만들어줘".into();
        app.run_prompt_analyze();
        assert!(!app.prompt_analysis.as_ref().unwrap().ready_to_execute);
        app.run_prompt_compile();
        assert!(
            app.compiled_prompt
                .as_ref()
                .unwrap()
                .contract_coverage_score
                >= 90
        );

        // Company Bootstrap
        app.boot_dir = tmp.path().join("desk-co").display().to_string();
        app.boot_name = "Desktop Co".into();
        app.run_bootstrap();
        assert!(app.boot_output.is_some());
        assert!(tmp.path().join("desk-co/company.yaml").exists());
    }
}
