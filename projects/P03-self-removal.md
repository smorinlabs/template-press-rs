# [ ] Project P03: Remove press from new projects (v8.0.0)

**References**

- **Trunk:** [PROJECTS.md](../PROJECTS.md)
- **Design:** [Self-removal design](../docs/superpowers/specs/2027-01-01-self-remove-design.md)
- **Plan:** [Self-removal plan](../docs/superpowers/plans/2027-01-01-self-remove.md)

**Goal/Requirement**: `press rebrand` removes `press` from the new project by default. A template whose output is
itself a template turns this off.

**Out of Scope**

- Projects that were already pressed
- Changes to the launch blueprints, which adopt the setting after the release

### Tests & Tasks

Each task writes its tests first.

- [ ] [P03-T01] Parse the `[self_remove]` table
- [ ] [P03-T02] Cut marked blocks from text
- [ ] [P03-T03] Search for leftover calls to `press`
- [ ] [P03-T04] Check and apply the removal
- [ ] [P03-T05] Record the removal in the receipt
- [ ] [P03-T06] Remove `press` during `press rebrand`
- [ ] [P03-T07] Rehearse the removal in `press verify`
- [ ] [P03-T08] Update the documentation and try the three launch blueprints

### Automated Verification

- `just check` passes
- `just ci-local` passes

### Manual Verification

- A project made from a copy of `py-launch-blueprint` has no `press verify` wiring, and its `just check` passes
