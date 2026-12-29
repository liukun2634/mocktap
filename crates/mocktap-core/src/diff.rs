use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::validator::{
    ContractReport, EndpointViolationGroup, Severity, ViolationDirection, escape_xml,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupCountDelta {
    pub group: EndpointViolationGroup,
    pub baseline_count: usize,
    pub current_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContractDiff {
    pub baseline_title: String,
    pub current_title: String,
    pub baseline_total_violations: usize,
    pub current_total_violations: usize,
    pub baseline_error_violations: usize,
    pub current_error_violations: usize,
    pub added: Vec<EndpointViolationGroup>,
    pub regressed: Vec<GroupCountDelta>,
    pub resolved: Vec<EndpointViolationGroup>,
    pub improved: Vec<GroupCountDelta>,
}

type GroupKey = (String, String, String, String, String);

fn group_key(g: &EndpointViolationGroup) -> GroupKey {
    let dir = match g.direction {
        ViolationDirection::Request => "request",
        ViolationDirection::Response => "response",
    };
    (
        g.method.clone(),
        g.path.clone(),
        dir.to_string(),
        g.pointer.clone(),
        g.code.clone(),
    )
}

impl ContractDiff {
    pub fn compare(baseline: &ContractReport, current: &ContractReport) -> Self {
        let mut base_map: BTreeMap<GroupKey, &EndpointViolationGroup> = BTreeMap::new();
        for g in &baseline.groups {
            base_map.insert(group_key(g), g);
        }

        let mut curr_map: BTreeMap<GroupKey, &EndpointViolationGroup> = BTreeMap::new();
        for g in &current.groups {
            curr_map.insert(group_key(g), g);
        }

        let mut added = Vec::new();
        let mut regressed = Vec::new();
        let mut resolved = Vec::new();
        let mut improved = Vec::new();

        for (k, cg) in &curr_map {
            match base_map.get(k) {
                None => added.push((*cg).clone()),
                Some(bg) => {
                    if cg.count > bg.count {
                        regressed.push(GroupCountDelta {
                            group: (*cg).clone(),
                            baseline_count: bg.count,
                            current_count: cg.count,
                        });
                    } else if cg.count < bg.count {
                        improved.push(GroupCountDelta {
                            group: (*cg).clone(),
                            baseline_count: bg.count,
                            current_count: cg.count,
                        });
                    }
                }
            }
        }

        for (k, bg) in &base_map {
            if !curr_map.contains_key(k) {
                resolved.push((*bg).clone());
            }
        }

        added.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.path.cmp(&b.path)));
        regressed.sort_by(|a, b| {
            (b.current_count - b.baseline_count)
                .cmp(&(a.current_count - a.baseline_count))
                .then_with(|| a.group.path.cmp(&b.group.path))
        });
        resolved.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.path.cmp(&b.path)));

        Self {
            baseline_title: baseline.spec_title.clone(),
            current_title: current.spec_title.clone(),
            baseline_total_violations: baseline.total_violations,
            current_total_violations: current.total_violations,
            baseline_error_violations: baseline.error_violations,
            current_error_violations: current.error_violations,
            added,
            regressed,
            resolved,
            improved,
        }
    }

    pub fn has_regressions(&self) -> bool {
        self.added.iter().any(|g| g.severity == Severity::Error)
            || self
                .regressed
                .iter()
                .any(|d| d.group.severity == Severity::Error)
    }

    pub fn to_table(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "mocktap diff — {} -> {}\n",
            self.baseline_title, self.current_title
        ));
        out.push_str(&format!(
            "  violations: {} -> {} (errors: {} -> {})\n",
            self.baseline_total_violations,
            self.current_total_violations,
            self.baseline_error_violations,
            self.current_error_violations
        ));
        out.push_str(&format!(
            "  added: {} | regressed: {} | resolved: {} | improved: {}\n",
            self.added.len(),
            self.regressed.len(),
            self.resolved.len(),
            self.improved.len()
        ));

        for g in &self.added {
            let ptr = if g.pointer.is_empty() {
                "/"
            } else {
                &g.pointer
            };
            out.push_str(&format!(
                "  [+NEW  {:>3}x] {:?} {} {} ({}) [{}] {}\n",
                g.count, g.direction, g.method, g.path, ptr, g.code, g.sample_message
            ));
        }
        for d in &self.regressed {
            let g = &d.group;
            let ptr = if g.pointer.is_empty() {
                "/"
            } else {
                &g.pointer
            };
            out.push_str(&format!(
                "  [+UP {:>2}->{:>2}] {:?} {} {} ({}) [{}] {}\n",
                d.baseline_count,
                d.current_count,
                g.direction,
                g.method,
                g.path,
                ptr,
                g.code,
                g.sample_message
            ));
        }
        for g in &self.resolved {
            let ptr = if g.pointer.is_empty() {
                "/"
            } else {
                &g.pointer
            };
            out.push_str(&format!(
                "  [-FIX  {:>3}x] {:?} {} {} ({}) [{}]\n",
                g.count, g.direction, g.method, g.path, ptr, g.code
            ));
        }
        out
    }

    pub fn to_markdown(&self) -> String {
        let mut md = String::new();
        md.push_str(&format!(
            "# OpenAPI Contract Diff — {}\n\n",
            self.current_title
        ));
        md.push_str(&format!(
            "- **Violations**: {} → {} (errors: {} → {})\n- **New regressions**: {} added, {} increased\n- **Resolved**: {} fixed, {} decreased\n\n",
            self.baseline_total_violations,
            self.current_total_violations,
            self.baseline_error_violations,
            self.current_error_violations,
            self.added.len(),
            self.regressed.len(),
            self.resolved.len(),
            self.improved.len(),
        ));

        if !self.added.is_empty() || !self.regressed.is_empty() {
            md.push_str("## Regressions\n\n");
            md.push_str("| Change | Direction | Method | Path | Pointer | Code | Message |\n");
            md.push_str("|---|---|---|---|---|---|---|\n");
            for g in &self.added {
                let ptr = if g.pointer.is_empty() {
                    "-"
                } else {
                    &g.pointer
                };
                md.push_str(&format!(
                    "| +{} (new) | {:?} | `{}` | `{}` | `{}` | `{}` | {} |\n",
                    g.count,
                    g.direction,
                    g.method,
                    g.path,
                    ptr,
                    g.code,
                    g.sample_message.replace('|', "\\|")
                ));
            }
            for d in &self.regressed {
                let g = &d.group;
                let ptr = if g.pointer.is_empty() {
                    "-"
                } else {
                    &g.pointer
                };
                md.push_str(&format!(
                    "| {} → {} | {:?} | `{}` | `{}` | `{}` | `{}` | {} |\n",
                    d.baseline_count,
                    d.current_count,
                    g.direction,
                    g.method,
                    g.path,
                    ptr,
                    g.code,
                    g.sample_message.replace('|', "\\|")
                ));
            }
            md.push('\n');
        }

        if !self.resolved.is_empty() {
            md.push_str("## Resolved\n\n");
            for g in &self.resolved {
                let ptr = if g.pointer.is_empty() {
                    "/"
                } else {
                    &g.pointer
                };
                md.push_str(&format!(
                    "- Fixed `{}` `{}` `{}` (`{}` — {}x)\n",
                    g.method, g.path, ptr, g.code, g.count
                ));
            }
            md.push('\n');
        }

        if self.added.is_empty() && self.regressed.is_empty() {
            md.push_str("No contract regressions detected.\n");
        }
        md
    }

    pub fn to_junit_xml(&self) -> String {
        let failures = self.added.len() + self.regressed.len();
        let tests = failures.max(1);
        let mut xml = String::new();
        xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        xml.push_str(&format!(
            "<testsuites tests=\"{tests}\" failures=\"{failures}\">\n"
        ));
        xml.push_str(&format!(
            "  <testsuite name=\"mocktap-diff: {}\" tests=\"{tests}\" failures=\"{failures}\">\n",
            escape_xml(&self.current_title)
        ));
        if failures == 0 {
            xml.push_str(
                "    <testcase classname=\"mocktap.diff\" name=\"no-contract-regressions\"/>\n",
            );
        } else {
            for g in &self.added {
                let ptr = if g.pointer.is_empty() {
                    "/"
                } else {
                    &g.pointer
                };
                let name = format!("NEW {} {} {} ({})", g.method, g.path, ptr, g.code);
                xml.push_str(&format!(
                    "    <testcase classname=\"mocktap.diff\" name=\"{}\">\n      <failure type=\"{}\" message=\"{}\">New violation ({}x): expected {}, actual {}</failure>\n    </testcase>\n",
                    escape_xml(&name),
                    escape_xml(&g.code),
                    escape_xml(&g.sample_message),
                    g.count,
                    escape_xml(&g.expected),
                    escape_xml(&g.actual),
                ));
            }
            for d in &self.regressed {
                let g = &d.group;
                let ptr = if g.pointer.is_empty() {
                    "/"
                } else {
                    &g.pointer
                };
                let name = format!("INCREASED {} {} {} ({})", g.method, g.path, ptr, g.code);
                xml.push_str(&format!(
                    "    <testcase classname=\"mocktap.diff\" name=\"{}\">\n      <failure type=\"{}\" message=\"{}\">Count increased {} -> {}</failure>\n    </testcase>\n",
                    escape_xml(&name),
                    escape_xml(&g.code),
                    escape_xml(&g.sample_message),
                    d.baseline_count,
                    d.current_count,
                ));
            }
        }
        xml.push_str("  </testsuite>\n</testsuites>\n");
        xml
    }

    pub fn to_github_annotations(&self) -> String {
        let mut out = String::new();
        for g in &self.added {
            let ptr = if g.pointer.is_empty() {
                "/"
            } else {
                &g.pointer
            };
            let level = match g.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            };
            out.push_str(&format!(
                "::{level} title=New contract violation {} {} ({})::{} {} {} [{}x] {}\n",
                g.method, g.path, g.code, g.method, g.path, ptr, g.count, g.sample_message
            ));
        }
        for d in &self.regressed {
            let g = &d.group;
            let ptr = if g.pointer.is_empty() {
                "/"
            } else {
                &g.pointer
            };
            out.push_str(&format!(
                "::error title=Regressed contract violation {} {} ({})::{} {} {} increased {} -> {}: {}\n",
                g.method, g.path, g.code, g.method, g.path, ptr, d.baseline_count, d.current_count, g.sample_message
            ));
        }
        out
    }
}
