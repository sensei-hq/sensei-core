# Checkpoint (current)

**Slice:** sensei-core issue burn-down (goal active 2026-12-31) — closed: #67, #81, #52, #86, #85. #53 slice 1 landed.

**Done:** #67 closed (CI already fixed, verified). #81 pin gate `dc066db6` (659→670 pins resolve as sets landed; 133 rotten downgraded under #83). #52 prune `0425afb0` (single-owner lists; vendor deviation documented; follow-ups #87/#88). #86 scenario sets `e4b20e15` (toggles 18 + health-probe 4 scenarios pinned). #85 Kotlin scenarios + spec-table drift fix (Kotlin/SQL already production; ratchet pin allowlisted #82). #53 slice 1 `54238ac3`: foundation::footprint measurement (volume/dir/footprint/thresholds/backup-candidates), issue progress-commented.

**Remain (open in sensei-core):** #53 slices 2-3 (enforcement: backup prune execution, scan deferral, memory watchdog; surfacing sensei-side), #49 dojo bind (strike stale Atlas scope first), #46 B1–B4, #48 M8 core slice (M-7 gating), #50 (split recommended; spec-table quick-fix DONE under #85), #82 vacuous pins (8 allowlisted: 7 ignored + kotlin ratchet; broader #[ignore] census pending), #83 NO TEST sweep (242 + 133 downgraded), #84 openspec (OWNER DECISION — recommend retire), #87 scope-change scan-state, #88 process_file pruned-path guard.

**Next command:** #53 slice 2 — backup prune execution in foundation::footprint (TDD), then #88.

**Open questions:** 1.0.0 scope call; #84 promote-vs-retire; #50 split approval; sensei#86 items 3+6.

**Known-broken:** nothing new. LICENSE holder rename committed both repos (core `895657ee`, sensei `bf7ab80ad` on main — flagged earlier).
