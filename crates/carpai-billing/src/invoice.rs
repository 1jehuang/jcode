//! Invoice generation — Markdown → local storage

use crate::types::{Invoice, InvoiceLineItem, InvoiceStatus, UsageCostBreakdown};
use chrono::Utc;
use std::path::PathBuf;
use uuid::Uuid;

/// Invoice generator
pub struct InvoiceGenerator {
    output_dir: PathBuf,
}

impl InvoiceGenerator {
    pub fn new(output_dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&output_dir);
        Self { output_dir }
    }

    /// Generate an invoice from a cost breakdown
    pub fn generate(
        &self,
        org_id: Uuid,
        subscription_id: Uuid,
        breakdown: &UsageCostBreakdown,
    ) -> anyhow::Result<Invoice> {
        let line_items: Vec<InvoiceLineItem> = breakdown
            .by_model
            .iter()
            .map(|mc| InvoiceLineItem {
                description: format!("{} tokens ({} prompt + {} completion)",
                    mc.model_name, mc.prompt_tokens, mc.completion_tokens),
                quantity: (mc.prompt_tokens + mc.completion_tokens) as f64 / 1000.0,
                unit: "1K tokens".into(),
                unit_price_usd: if mc.completion_tokens > 0 {
                    mc.cost_usd / ((mc.prompt_tokens + mc.completion_tokens) as f64 / 1000.0).max(1.0)
                } else {
                    0.0
                },
                amount_usd: mc.cost_usd,
            })
            .collect();

        let invoice = Invoice {
            id: Uuid::new_v4(),
            org_id,
            subscription_id,
            stripe_invoice_id: None,
            status: InvoiceStatus::Draft,
            amount_usd: breakdown.total_cost_usd,
            currency: "USD".into(),
            period_start: breakdown.period.start,
            period_end: breakdown.period.end,
            line_items,
            paid_at: None,
            created_at: Utc::now(),
        };

        // Save as Markdown
        let content = self.render_invoice_markdown(&invoice);
        let filename = format!("invoice_{}_{}.md", org_id, invoice.id);
        let path = self.output_dir.join(&filename);
        std::fs::write(&path, &content)?;

        Ok(invoice)
    }

    fn render_invoice_markdown(&self, invoice: &Invoice) -> String {
        let mut md = String::new();
        md.push_str(&format!("# Invoice #{}\n\n", invoice.id));
        md.push_str(&format!("**Date**: {}\n", invoice.created_at.format("%Y-%m-%d")));
        md.push_str(&format!("**Period**: {} → {}\n",
            invoice.period_start.format("%Y-%m-%d"),
            invoice.period_end.format("%Y-%m-%d")));
        md.push_str(&format!("**Status**: {:?}\n\n", invoice.status));
        md.push_str("## Line Items\n\n");
        md.push_str("| Description | Qty (1K tokens) | Unit Price | Amount |\n");
        md.push_str("|-------------|-----------------|------------|--------|\n");
        for item in &invoice.line_items {
            md.push_str(&format!("| {} | {:.1} | ${:.4} | ${:.2} |\n",
                item.description, item.quantity, item.unit_price_usd, item.amount_usd));
        }
        md.push_str(&format!("\n**Total**: ${:.2}\n", invoice.amount_usd));
        md
    }
}
