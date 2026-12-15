//! What a view of the transactions behind each step needs beside a role's state: which
//! transaction records a role may see, and for every finished step its id, a machine-readable
//! code, the values its message names and its shape, which says whether the step was one
//! atomic transaction, two of which the network executed the second, or no transaction at all.

use serde::Serialize;
use serde_json::{Value, json};

use drex_credit::faucets::{
    ERR_ACCOUNT_IS_BLOCKED, ERR_RECEIVE_RESTRICTED_CCB, ERR_SEND_RESTRICTED_CCB,
    ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE,
};

use super::{
    super::record::{Log, SHOWN, TxRecord},
    Action, FUNDS, Request,
    messages::Role,
};

/// What a step consisted of, counted from its transaction records and outgoing messages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct Shape {
    /// The transactions the step committed: the role's own and the network's.
    pub transactions: usize,
    /// `network` if the step took two transactions and the network executed the second: the
    /// step is not atomic, and its second half follows once the network picks the note up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub second: Option<&'static str>,
    /// Off-chain messages successfully dispatched in-process or queued in the split outbox.
    #[serde(skip_serializing_if = "is_zero")]
    pub messages: usize,
    /// The transactions the chain's rules rejected at execution. Nothing was submitted.
    #[serde(skip_serializing_if = "is_zero")]
    pub rejected: usize,
    /// Who executed each committed transaction, in order: `own` or `network`.
    pub kinds: Vec<&'static str>,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

fn shape<'a>(records: impl Iterator<Item = &'a TxRecord>, messages: usize) -> Shape {
    let mut kinds = Vec::new();
    let mut rejected = 0;
    for record in records {
        if record.kind == "rejected" {
            rejected += 1;
        } else {
            kinds.push(record.kind);
        }
    }
    Shape {
        transactions: kinds.len(),
        second: (kinds == ["own", "network"]).then_some("network"),
        messages,
        rejected,
        kinds,
    }
}

/// The values a step's message names, as the request holds them. The blocks and transactions
/// are added when the step finishes.
pub(super) fn facts(request: &Request) -> Value {
    const JS_MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
    let mut facts = json!({"actor": request.actor.name()});
    if let Some(target) = request.target {
        facts["target"] = json!(target.name());
    }
    if request.pool {
        facts["target"] = json!(super::views::POOL);
    }
    if let Some(loan) = request.loan {
        facts["loan"] = json!(loan.to_hex());
    }
    if request.amount > 0 {
        facts["amount"] = json!(request.amount);
        if request.amount > JS_MAX_SAFE_INTEGER {
            facts["amountExact"] = json!(request.amount.to_string());
        }
    }
    if request.action == Action::ProposeLoan {
        facts["interestPercent"] = json!(request.percent);
    }
    facts
}

/// A code for the reason the chain's rules rejected a transaction.
pub(super) fn rejection_code(reason: &str) -> &'static str {
    if reason.contains(ERR_ACCOUNT_IS_BLOCKED) {
        "account-blocked"
    } else if reason.contains(ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE) {
        "exceeds-unrestricted-balance"
    } else if reason.contains(ERR_SEND_RESTRICTED_CCB)
        || reason.contains(ERR_RECEIVE_RESTRICTED_CCB)
    {
        "ccb-restricted"
    } else {
        "other"
    }
}

/// A code for the reason an action cannot be taken now, which a page shows next to its
/// button. The reasons are the ones `Action::request` and the services give.
pub(super) fn reason_code(reason: &str) -> &'static str {
    const EXACT: [(&str, &str); 9] = [
        ("A step is running.", "busy"),
        (
            "The demo accounts are still being provisioned.",
            "provisioning",
        ),
        (
            "This scenario could not be provisioned. Start a fresh one.",
            "not-provisioned",
        ),
        (
            "No unclaimed note is addressed to this account.",
            "nothing-to-claim",
        ),
        (
            "Nothing is confiscated and not yet re-minted.",
            "nothing-to-remint",
        ),
        (
            "This account already claims by itself.",
            "already-automatic",
        ),
        (
            "This account already claims only when asked.",
            "already-manual",
        ),
        (
            "The authority already decrypts every block.",
            "already-decrypting",
        ),
        ("The authority is not decrypting.", "not-decrypting"),
    ];
    if let Some((_, code)) = EXACT.iter().find(|(text, _)| *text == reason) {
        return code;
    }
    if reason.contains(" stablecoins available of the ") {
        "insufficient-available"
    } else if reason.contains(" holds ") && reason.contains(" stablecoins and the ") {
        "insufficient-balance"
    } else if reason.contains(" must be between 1 and ") {
        "amount-out-of-range"
    } else if reason.contains(" needs the parameter ") || reason.contains(" cannot be the ") {
        "missing-parameter"
    } else {
        "other"
    }
}

/// An action as a role's state lists it: whether the role can take it now, and why not.
pub(super) fn action_json(name: &str, label: &str, summary: &str, reason: Option<String>) -> Value {
    json!({
        "name": name,
        "label": label,
        "summary": summary,
        "available": reason.is_none(),
        "reasonCode": reason.as_deref().map(reason_code),
        "reason": reason,
    })
}

/// The facts of a step an account took by itself, which nobody asked for.
pub(super) fn automatic(request: &Request) -> Value {
    let mut facts = facts(request);
    facts["automatic"] = json!(true);
    facts
}

/// What an outcome says about its step beside the message, for a program to read.
#[derive(Clone, Debug, Serialize)]
pub(super) struct StepInfo {
    /// Numbers the steps of this process. The step's transaction records and events carry it.
    pub id: u64,
    /// The action and how it ended, such as `fund-loan.confirmed`.
    pub code: String,
    pub facts: Value,
    pub shape: Shape,
}

impl StepInfo {
    /// `facts` are the step's from its request, `messages` how many messages it sent.
    pub fn finish(
        id: u64,
        action: &str,
        outcome: &str,
        mut facts: Value,
        log: &Log,
        messages: usize,
    ) -> Self {
        if !facts.is_object() {
            facts = json!({});
        }
        let shape = log.with_records(|records| {
            let of_step = || records.iter().filter(|record| record.step == id);
            facts["blocks"] = json!(of_step().filter_map(|tx| tx.block).collect::<Vec<_>>());
            facts["transactions"] = json!(
                of_step()
                    .filter_map(|tx| tx.id.as_deref())
                    .collect::<Vec<_>>()
            );
            if let Some(reason) = of_step().find_map(|tx| tx.rejection.as_deref()) {
                facts["rejection"] = json!(reason);
                facts["rejectionCode"] = json!(rejection_code(reason));
            }
            shape(of_step(), messages)
        });
        Self {
            id,
            code: format!("{action}.{outcome}"),
            facts,
            shape,
        }
    }
}

/// The newest records of a process that holds one role only.
pub(super) fn newest(log: &Log) -> Vec<TxRecord> {
    log.with_records(|records| records.iter().rev().take(SHOWN).cloned().collect())
}

/// The records as a role's state shows them. A fund is not told who borrows, and the repayment
/// note it consumes was created by the borrower's account. So a fund's records name the sender
/// of a note only where it is the fund itself, whatever the fund's wallet holds.
pub(super) fn shown_to(role: Role, account: &str, mut records: Vec<TxRecord>) -> Vec<TxRecord> {
    if FUNDS.contains(&role) {
        for record in &mut records {
            for note in &mut record.outputs {
                if note.sender.as_deref() != Some(account) {
                    note.sender = None;
                }
            }
            for note in &mut record.inputs {
                let collection = record.action == "accept-repayment"
                    && record.kind == "own"
                    && note.script == Some("SWAP");
                if !collection && note.sender.as_deref() != Some(account) {
                    note.sender = None;
                }
            }
        }
    }
    records
}

/// Add the transactions to a role's state, if the role has one.
pub(super) fn attach(state: &mut Value, transactions: Vec<TxRecord>) {
    if state.is_object() {
        state["transactions"] = json!(transactions);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        Params,
        views::{CustomerView, Phase, Snapshot},
    };
    use super::{
        super::super::record::{
            Records,
            tests::{register_sample_roles, sample},
        },
        *,
    };

    #[test]
    fn a_confirmed_freeze_preserves_amounts_beyond_javascript_safe_integers() {
        let mut snapshot = Snapshot {
            phase: Phase::Ready,
            ..Snapshot::default()
        };
        snapshot.authority.customers.push(CustomerView {
            role: Some(Role::Holder),
            account: String::new(),
            public_balance: Some(9_007_199_254_740_993),
            blocked: false,
            frozen: 0,
            confiscated: 0,
            balance: None,
            in_transit: None,
        });
        let log = Log::default();
        log.push(sample(1, "own", "0xauthority"));
        for (amount, exact) in [
            (9_007_199_254_740_991, None),
            (9_007_199_254_740_992, Some("9007199254740992")),
            (9_007_199_254_740_993, Some("9007199254740993")),
        ] {
            let request = Action::Freeze
                .request(
                    &snapshot,
                    &Params {
                        target: Some(Role::Holder.name().into()),
                        amount: Some(amount),
                        ..Params::default()
                    },
                )
                .unwrap();
            let info = StepInfo::finish(1, "freeze", "confirmed", facts(&request), &log, 0);
            let wire = serde_json::to_value(info).unwrap();
            let facts = &wire["facts"];
            assert_eq!(facts["amount"].as_u64(), Some(amount));
            assert_eq!(facts.get("amountExact"), exact.map(Value::from).as_ref());
        }
    }

    fn ids(records: &[TxRecord]) -> Vec<(u64, &'static str, &str)> {
        records
            .iter()
            .map(|record| (record.step, record.kind, record.account.id.as_str()))
            .collect()
    }

    /// The privacy boundary of the single process: a role's state must hold no record of
    /// another role's transaction.
    #[test]
    fn a_role_sees_its_own_account_and_the_network_transactions_of_its_own_steps() {
        let mut records = Records::default();
        let log = records.log();
        register_sample_roles(&log);
        for (actor, tx) in [
            // provisioning, which no role started
            (None, sample(1, "own", "0xdistributor")),
            (None, sample(1, "own", "0xcreditor")),
            (None, sample(1, "network", "0xstablecoin")),
            // the originator issues the bond: its own transaction and the faucet's
            (Some("originator"), sample(2, "own", "0xoriginator")),
            (Some("originator"), sample(2, "network", "0xbond-faucet")),
            // the creditor fills the issue note and later the repayment note
            (Some("borrower"), sample(3, "own", "0xcreditor")),
            (Some("borrower"), sample(4, "rejected", "0xborrower")),
            (Some("creditor"), sample(5, "own", "0xcreditor")),
            (Some("creditor"), sample(5, "network", "0xbond-faucet")),
            // outside any step
            (Some("investor"), sample(0, "network", "0xbond-faucet")),
        ] {
            records.set_step(tx.step, actor);
            log.push(tx);
        }
        let shown = |role| log.with_records(|records| records.for_role(role, &format!("0x{role}")));
        let originator = shown("originator");
        assert_eq!(
            ids(&originator),
            [(2, "network", "0xbond-faucet"), (2, "own", "0xoriginator")]
        );
        let creditor = shown("creditor");
        assert_eq!(
            ids(&creditor),
            [
                (5, "network", "0xbond-faucet"),
                (5, "own", "0xcreditor"),
                (3, "own", "0xcreditor"),
                (1, "own", "0xcreditor"),
            ]
        );
        // a role that started a step sees no other account's own transaction in it
        assert_eq!(ids(&shown("borrower")), [(4, "rejected", "0xborrower")]);
        // and a step id of zero is no step
        assert!(shown("investor").is_empty());
    }

    #[test]
    fn a_fund_is_shown_no_sender_but_itself() {
        // the fund's own payment, and its transaction that consumed a note of another account
        let mut own = sample(1, "own", "0xfund");
        own.inputs[0].sender = Some("0xborrower".into());
        let records = vec![own];
        for fund in FUNDS {
            let shown = shown_to(fund, "0xfund", records.clone());
            assert_eq!(shown[0].inputs[0].sender, None);
            assert_eq!(shown[0].outputs[0].sender.as_deref(), Some("0xfund"));
            assert!(
                !serde_json::to_string(&shown)
                    .unwrap()
                    .contains("0xborrower")
            );
            // nothing else of the record changes
            let mut expected = records.clone();
            expected[0].inputs[0].sender = None;
            assert_eq!(shown, expected);
        }
        // every other role is shown its records as they are
        for role in [
            Role::Borrower,
            Role::Originator,
            Role::Authority,
            Role::Holder,
        ] {
            assert_eq!(shown_to(role, "0xfund", records.clone()), records);
        }
    }

    #[test]
    fn each_view_shows_only_its_newest_records() {
        let log = Log::default();
        register_sample_roles(&log);
        for step in 1..=40 {
            log.push(sample(step, "own", "0xholder"));
        }
        log.push(sample(41, "rejected", "0xcreditor"));
        log.push(sample(42, "own", "0xcreditor"));

        let steps =
            |records: &[TxRecord]| records.iter().map(|record| record.step).collect::<Vec<_>>();
        assert_eq!(steps(&newest(&log)), (13..=42).rev().collect::<Vec<_>>());
        log.with_records(|records| {
            let shown = records.for_role("holder", "0xholder");
            assert_eq!(steps(&shown), (11..=40).rev().collect::<Vec<_>>());
            let chain = records.public();
            assert_eq!(
                steps(&chain),
                std::iter::once(42)
                    .chain((12..=40).rev())
                    .collect::<Vec<_>>()
            );
        });
    }

    #[test]
    fn the_network_view_holds_what_the_chain_holds() {
        use super::super::super::record::{Attachment, NoteSide};

        let log = Log::default();
        register_sample_roles(&log);
        log.push(sample(1, "own", "0xcreditor"));
        log.push(sample(2, "rejected", "0xholder"));
        let shown = log.with_records(|records| records.public());
        assert_eq!(ids(&shown), [(1, "own", "0xcreditor")]);
        assert_eq!(shown[0].account.details, "commitments");
        assert_eq!(
            shown[0].inputs,
            [NoteSide {
                nullifier: Some("nullifier-of-0xin".into()),
                known: "nullifier",
                ..NoteSide::default()
            }]
        );
        assert_eq!(
            shown[0].outputs,
            [NoteSide {
                id: Some("0xout".into()),
                note_type: Some("private"),
                sender: Some("0xcreditor".into()),
                tag: Some(7),
                attachments: Some(vec![Attachment {
                    scheme: 3,
                    words: Some(vec!["0xword".into()]),
                }]),
                created_block: Some(11),
                known: "header",
                ..NoteSide::default()
            }]
        );
    }

    #[test]
    fn a_shape_says_how_many_transactions_a_step_took_and_who_executed_them() {
        let log = Log::default();
        for record in [
            sample(1, "own", "0xcreditor"),
            sample(2, "own", "0xoriginator"),
            sample(3, "rejected", "0xholder"),
            sample(2, "network", "0xbond-faucet"),
            sample(4, "network", "0xbond-faucet"),
            sample(2, "rejected", "0xoriginator"),
        ] {
            log.push(record);
        }
        let json = |step, messages| {
            let info = StepInfo::finish(step, "pay", "confirmed", Value::Null, &log, messages);
            serde_json::to_value(info.shape).unwrap()
        };
        // one atomic transaction
        assert_eq!(json(1, 0), json!({"transactions": 1, "kinds": ["own"]}));
        // two transactions, the second by the network
        assert_eq!(
            json(2, 1),
            json!({
                "transactions": 2, "second": "network", "kinds": ["own", "network"],
                "messages": 1, "rejected": 1,
            })
        );
        // nothing on-chain: the step only sent messages
        assert_eq!(
            json(9, 2),
            json!({"transactions": 0, "messages": 2, "kinds": []})
        );
        assert_eq!(
            json(3, 0),
            json!({"transactions": 0, "rejected": 1, "kinds": []})
        );
        // a step resumed after its own transaction: only the network's is left
        assert_eq!(json(4, 0), json!({"transactions": 1, "kinds": ["network"]}));
    }

    #[test]
    fn a_reason_and_a_rejection_have_codes() {
        for (reason, code) in [
            ("A step is running.", "busy"),
            (
                "No unclaimed note is addressed to this account.",
                "nothing-to-claim",
            ),
            (
                "Nothing is confiscated and not yet re-minted.",
                "nothing-to-remint",
            ),
            (
                "Company A (borrower) holds 0 stablecoins and the least to send is 1.",
                "insufficient-balance",
            ),
            (
                "Company B (account holder) has 0 stablecoins available of the 500 it holds, and the \
                 least to send is 1.",
                "insufficient-available",
            ),
            (
                "The amount must be between 1 and 35, not 36.",
                "amount-out-of-range",
            ),
            ("pay needs the parameter `amount`.", "missing-parameter"),
            ("Something nobody listed.", "other"),
        ] {
            assert_eq!(reason_code(reason), code, "{reason}");
        }
        let action = action_json(
            "claim",
            "Claim",
            "Consumes.",
            Some("A step is running.".into()),
        );
        assert_eq!(
            (
                &action["available"],
                &action["reasonCode"],
                &action["reason"]
            ),
            (&json!(false), &json!("busy"), &json!("A step is running."))
        );
        let action = action_json("claim", "Claim", "Consumes.", None);
        assert_eq!(
            (
                &action["available"],
                &action["reasonCode"],
                &action["reason"]
            ),
            (&json!(true), &Value::Null, &Value::Null)
        );

        assert_eq!(rejection_code(ERR_ACCOUNT_IS_BLOCKED), "account-blocked");
        assert_eq!(rejection_code(ERR_SEND_RESTRICTED_CCB), "ccb-restricted");
        assert_eq!(rejection_code(ERR_RECEIVE_RESTRICTED_CCB), "ccb-restricted");
        assert_eq!(
            rejection_code(ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE),
            "exceeds-unrestricted-balance"
        );
        assert_eq!(
            rejection_code("assertion failed at clock cycle 12"),
            "other"
        );
    }

    #[test]
    fn a_finished_step_names_its_code_and_the_blocks_and_transactions_of_its_records() {
        let log = Log::default();
        log.push(sample(7, "own", "0xoriginator"));
        log.push(sample(8, "rejected", "0xholder"));
        log.push(sample(9, "own", "0xcreditor"));
        let mut network = sample(7, "network", "0xbond-faucet");
        network.block = Some(13);
        network.id = Some("0xnetwork".into());
        log.push(network);
        let facts = json!({"actor": "originator", "loan": "0xloan"});
        let info = StepInfo::finish(7, "issue-bond", "confirmed", facts, &log, 0);
        assert_eq!(
            serde_json::to_value(&info).unwrap(),
            json!({
                "id": 7,
                "code": "issue-bond.confirmed",
                "facts": {
                    "actor": "originator",
                    "loan": "0xloan",
                    "blocks": [12, 13],
                    "transactions": ["0xtx", "0xnetwork"],
                },
                "shape": {"transactions": 2, "second": "network", "kinds": ["own", "network"]},
            })
        );
        let info = StepInfo::finish(8, "pay", "rejected", Value::Null, &log, 0);
        assert_eq!(info.code, "pay.rejected");
        assert_eq!(
            info.facts,
            json!({
                "blocks": [],
                "transactions": [],
                "rejection": "account is blocked",
                "rejectionCode": "account-blocked",
            })
        );
    }
}
