//! Criterion benches for the pure hot paths quoted in docs/performance.md:
//! rule matching over 1k rules, search query parsing, coalesce-key lookup on a
//! full prompt queue, and activity bucket aggregation over 50k samples.

use std::hint::black_box;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use criterion::{BatchSize, Criterion};
use informant::application::activity_chart::{ChartEvent, ChartNow, Range, buckets};
use informant::domain::connection::Connection;
use informant::domain::prompt::{
    AnsweredBy, Decision, PromptId, PromptLimits, PromptQueue, Submit,
};
use informant::domain::rule::{Operand, Operator, Rule, rule_matches};
use informant::domain::search::Query;
use informant::domain::value::{Pid, Port, Protocol, RuleDuration, RuleName, Uid, Verdict};

const NANOS: i64 = 1_000_000_000;
const FIXED_NOW_SECS: i64 = 1_772_971_200;

fn fixture_conn() -> Option<Connection> {
    Some(Connection {
        protocol: Protocol::Tcp,
        src_ip: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
        src_port: Port(51234),
        dst_ip: IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
        dst_host: Some("www.example.com".parse().ok()?),
        dst_port: Port(443),
        uid: Uid(1000),
        pid: Pid(4242),
        process_path: Some("/usr/bin/curl".parse().ok()?),
        detail: None,
    })
}

fn indexed_conn(index: i32) -> Option<Connection> {
    let host = format!("h{index}.example.com");
    let process = format!("/usr/bin/app{index}");
    Some(Connection {
        protocol: Protocol::Tcp,
        src_ip: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
        src_port: Port(51234),
        dst_ip: IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
        dst_host: Some(host.parse().ok()?),
        dst_port: Port(443),
        uid: Uid(1000),
        pid: Pid(4242),
        process_path: Some(process.parse().ok()?),
        detail: None,
    })
}

fn build_rules(count: i32) -> Option<Vec<Rule>> {
    let mut rules = Vec::with_capacity(usize::try_from(count).ok()?);
    for index in 0..count {
        let process =
            Operator::simple(Operand::ProcessPath, &format!("/usr/bin/app{index}"), false).ok()?;
        let operator = if (index & 1) == 0 {
            let host = Operator::simple(Operand::DestHost, &format!("h{index}.example.com"), false)
                .ok()?;
            Operator::list(vec![host, process]).ok()?
        } else {
            process
        };
        rules.push(Rule {
            name: format!("allow-rule-{index}").parse::<RuleName>().ok()?,
            description: String::new(),
            enabled: true,
            precedence: false,
            nolog: false,
            verdict: Verdict::Allow,
            duration: RuleDuration::Always,
            operator,
            created: 1_700_000_000,
        });
    }
    Some(rules)
}

fn full_queue(target: Connection) -> Option<PromptQueue> {
    let mut queue = PromptQueue::new(PromptLimits::default());
    let mut now = 0_i64;
    for round in 0..16_i32 {
        let mut answers: Vec<PromptId> = Vec::new();
        for slot in 0..32_i32 {
            let conn = indexed_conn(round * 32 + slot)?;
            if let Submit::NewPrompt(id) = queue.submit(conn, now) {
                answers.push(id);
            }
        }
        now = now.saturating_add(1);
        for id in answers {
            let decision = Decision::once(Verdict::Allow);
            let _ = queue.answer(id, decision, AnsweredBy::User, now);
        }
    }
    for slot in 0..31_i32 {
        let conn = indexed_conn(10_000 + slot)?;
        let _ = queue.submit(conn, now);
    }
    let _ = queue.submit(target, now);
    Some(queue)
}

fn chart_samples() -> Option<Vec<ChartEvent>> {
    let count = 50_000_i32;
    let end = FIXED_NOW_SECS * NANOS;
    let span = 3_600_i64 * NANOS;
    let mut samples = Vec::with_capacity(usize::try_from(count).ok()?);
    for index in 0..count {
        let numerator = i64::from(index).checked_mul(span)?;
        let at = end - span + numerator / i64::from(count);
        let phase = index.rem_euclid(3).unsigned_abs();
        samples.push(ChartEvent {
            at_nanos: at,
            allowed: u64::from(phase),
            denied: u64::from(index.rem_euclid(5).unsigned_abs()),
            silent: u64::from(index.rem_euclid(7).unsigned_abs()),
        });
    }
    Some(samples)
}

fn benches(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("hot_paths");
    group
        .warm_up_time(Duration::from_millis(500))
        .measurement_time(Duration::from_secs(2))
        .sample_size(50);

    if let Some(conn) = fixture_conn()
        && let Some(rules) = build_rules(1_000)
    {
        group.bench_function("rule_matches_1k_rules", |bencher| {
            bencher.iter(|| {
                let matched = rules
                    .iter()
                    .filter(|rule| rule_matches(rule, black_box(&conn)))
                    .count();
                black_box(matched)
            });
        });
    }

    let query_text =
        "app:firefox host:*.example.com port:443 denied since:1h -country:de \"hello world\"";
    group.bench_function("query_parse", |bencher| {
        bencher.iter(|| black_box(Query::parse(black_box(query_text))));
    });

    if let Some(target) = indexed_conn(10_031)
        && let Some(mut queue) = full_queue(target.clone())
    {
        let request = target;
        group.bench_function("coalesce_key_lookup", |bencher| {
            bencher.iter_batched(
                || black_box(request.clone()),
                |conn| {
                    let outcome = queue.submit(conn, 2);
                    black_box(outcome);
                },
                BatchSize::SmallInput,
            );
        });
    }

    if let Some(samples) = chart_samples() {
        let now = ChartNow::fixed(FIXED_NOW_SECS * NANOS, 0);
        group.bench_function("buckets_50k_hour", |bencher| {
            bencher.iter(|| black_box(buckets(black_box(&samples), Range::Hour, &now)));
        });
        group.bench_function("buckets_50k_day", |bencher| {
            bencher.iter(|| black_box(buckets(black_box(&samples), Range::Day, &now)));
        });
    }

    group.finish();
}

fn main() {
    let mut criterion = Criterion::default().configure_from_args();
    benches(&mut criterion);
    criterion.final_summary();
}
