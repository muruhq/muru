//! A release's rules for some of its requests (design specification
//! section 4.6, ADR 0109), the `[[tool.muru.requests]]` entries of its
//! project or of its declared table: checked, carried to the edge, and
//! described for reports.

use muru_proto::edge::v1 as pb;

use crate::model::ServedLimits;

/// The rules as the edge takes them, in a snapshot or from a
/// development run: checked as `muru_config::check_request_rules` checks
/// them and as the edge compiles them, so a rule the edge would refuse
/// is refused here with the path it is for.
pub fn messages(rules: &[muru_config::RequestRule]) -> Result<Vec<pb::RequestRule>, String> {
    let resolved = muru_config::check_request_rules(rules)?;
    let mut messages = Vec::with_capacity(rules.len());

    for (rule, settings) in rules.iter().zip(resolved) {
        let named = name(rule);

        let compression = rule
            .compression
            .as_ref()
            .map(crate::daemon::compression_choice)
            .transpose()
            .map_err(|error| format!("requests rule {named}: compression: {error}"))?;

        messages.push(pb::RequestRule {
            paths: settings.paths,
            exact: settings.exact,
            client_classes: settings.matches.client_class,
            hosts: settings.matches.host,
            methods: settings.matches.method,
            limits: ServedLimits::from_settings(&settings.limits).message(),
            upload: settings.upload.map(|upload| pb::Upload {
                mode: upload.mode,
                max_file_size: upload.max_file_size.unwrap_or(0),
                max_files: upload.max_files,
                hash: upload.hash,
                precheck: upload.precheck,
                spool_quota: upload.spool_quota,
            }),
            compression,
            response_headers: rule
                .response_headers
                .as_ref()
                .map(crate::daemon::response_headers_message),
            chunked_body: settings.chunked_body.unwrap_or_default(),
            request_encoding: settings.request_encoding.unwrap_or_default(),
        });
    }

    muru_edge::rules::Rules::compile(&messages)?;
    Ok(messages)
}

/// Rewrite rules (section 4.23) as the edge takes them, in a snapshot or
/// from a development run: checked as `muru_config::check_rewrite_rules`
/// checks them and as the edge compiles them.
pub fn rewrite_messages(
    rules: &[muru_config::RewriteRule],
) -> Result<Vec<pb::RewriteRule>, String> {
    muru_config::check_rewrite_rules(rules)?;

    let messages: Vec<pb::RewriteRule> = rules
        .iter()
        .map(|rule| pb::RewriteRule {
            from: rule.from.clone(),
            to: rule.to.clone(),
            query: rule
                .query
                .map(|query| query.name().to_owned())
                .unwrap_or_default(),
            redirect: match rule.redirect {
                Some(muru_config::RedirectLasting::Temporary) => "temporary".to_owned(),
                Some(muru_config::RedirectLasting::Permanent) => "permanent".to_owned(),
                None => String::new(),
            },
            get: rule.method == Some(muru_config::RewriteMethod::Get),
        })
        .collect();

    muru_edge::rewrite::Rules::compile(&messages)?;
    Ok(messages)
}

/// Rewrite rules as reports list them, one phrase each in order.
pub fn describe_rewrite(rules: &[muru_config::RewriteRule]) -> String {
    rules
        .iter()
        .map(muru_config::RewriteRule::describe)
        .collect::<Vec<_>>()
        .join("; ")
}

/// What a rule is for, as reports name it: its paths, `exact` and the
/// lists of its `match`.
pub fn name(rule: &muru_config::RequestRule) -> String {
    let mut parts = Vec::new();

    if !rule.paths.is_empty() {
        parts.push(rule.paths.join(" "));
    }

    if rule.exact == Some(true) {
        parts.push("exact".to_owned());
    }

    if let Some(matches) = &rule.matches {
        for (key, values) in [
            ("method", &matches.method),
            ("host", &matches.host),
            ("client_class", &matches.client_class),
        ] {
            if !values.is_empty() {
                parts.push(format!("{key} {}", values.join(",")));
            }
        }
    }

    parts.join(" ")
}

/// The limits each rule sets, with the rule's name, those that set any.
/// A rule that no longer checks, which only a record from another
/// version could hold, gives none.
pub fn limits_of(rules: &[muru_config::RequestRule]) -> Vec<(String, ServedLimits)> {
    rules
        .iter()
        .filter_map(|rule| {
            let limits = muru_config::check_request_limits(
                rule.max_body_size.as_deref(),
                rule.timeouts.as_ref(),
                rule.websocket_max_message_size.as_deref(),
            )
            .ok()?;

            (!limits.is_empty()).then(|| (name(rule), ServedLimits::from_settings(&limits)))
        })
        .collect()
}

/// What a rule sets, as one phrase a key: its limits, its upload keys,
/// and that it has compression settings or response headers.
pub fn settings_of(rule: &muru_config::RequestRule) -> Vec<String> {
    let mut parts = Vec::new();

    if let Some(size) = &rule.max_body_size {
        parts.push(format!("max_body_size {size}"));
    }

    if let Some(timeouts) = &rule.timeouts {
        for (key, value) in [
            ("queue_timeout", &timeouts.queue_timeout),
            ("request_deadline", &timeouts.request_deadline),
            ("body_idle_timeout", &timeouts.body_idle_timeout),
            ("response_idle_timeout", &timeouts.response_idle_timeout),
        ] {
            if let Some(value) = value {
                parts.push(format!("{key} {value}"));
            }
        }
    }

    if let Some(size) = &rule.websocket_max_message_size {
        parts.push(format!("websocket_max_message_size {size}"));
    }

    if let Some(mode) = &rule.upload {
        parts.push(format!("upload {mode}"));
    }

    if rule.precheck == Some(true) {
        parts.push("precheck".to_owned());
    }

    if let Some(size) = &rule.max_file_size {
        parts.push(format!("max_file_size {size}"));
    }

    if let Some(files) = rule.max_files {
        parts.push(format!("max_files {files}"));
    }

    if let Some(hash) = &rule.hash {
        parts.push(format!("hash {}", hash.join(",")));
    }

    if let Some(mode) = &rule.chunked_body {
        parts.push(format!("chunked_body {mode}"));
    }

    if let Some(mode) = &rule.request_encoding {
        parts.push(format!("request_encoding {mode}"));
    }

    if let Some(compression) = &rule.compression {
        parts.push(match compression.enabled {
            Some(false) => "compression off".to_owned(),
            _ => "compression".to_owned(),
        });
    }

    if let Some(headers) = &rule.response_headers {
        let names: Vec<&str> = headers
            .remove
            .iter()
            .chain(headers.set.keys())
            .chain(headers.add.keys())
            .map(String::as_str)
            .collect();
        parts.push(format!("response_headers {}", names.join(",")));
    }

    parts
}

/// The rules as one phrase, for comparing a declared release with the
/// recorded one.
pub fn describe(rules: &[muru_config::RequestRule]) -> String {
    if rules.is_empty() {
        return "none".to_owned();
    }

    rules
        .iter()
        .map(|rule| format!("{}: {}", name(rule), settings_of(rule).join(" ")))
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(text: &str) -> Vec<muru_config::RequestRule> {
        #[derive(serde::Deserialize)]
        struct Table {
            requests: Vec<muru_config::RequestRule>,
        }

        toml::from_str::<Table>(text).expect("parses").requests
    }

    #[test]
    fn rules_reach_the_edge_as_it_reads_them() {
        let rules = rules(
            "[[requests]]\n\
             paths = ['/api/v1/sites/*/*/deploys/']\n\
             match = { method = ['post'], host = ['Example.COM'] }\n\
             upload = 'raw'\n\
             precheck = true\n\
             max_body_size = '100MB'\n\
             timeouts = { request_deadline = '10m' }\n\
             \n\
             [[requests]]\n\
             paths = ['/events']\n\
             exact = true\n\
             compression = { enabled = false }\n\
             response_headers = { set = { 'Cache-Control' = 'no-store' } }\n\
             \n\
             [[requests]]\n\
             paths = ['/ingest']\n\
             chunked_body = 'stream'\n\
             request_encoding = 'decode'\n",
        );
        let messages = messages(&rules).expect("checks");
        assert_eq!(messages[2].chunked_body, "stream");
        assert_eq!(messages[0].chunked_body, "");
        assert_eq!(messages[2].request_encoding, "decode");
        assert_eq!(messages[0].request_encoding, "");

        assert_eq!(messages[0].paths, ["/api/v1/sites/*/*/deploys"]);
        assert_eq!(messages[0].methods, ["POST"]);
        assert_eq!(messages[0].hosts, ["example.com"]);
        let limits = messages[0].limits.as_ref().expect("limits");
        assert_eq!(limits.max_body_size, 100 * 1024 * 1024);
        assert_eq!(limits.request_deadline_ms, 600_000);
        let upload = messages[0].upload.as_ref().expect("upload");
        assert_eq!(upload.mode, "raw");
        assert!(upload.precheck);
        assert_eq!(upload.hash, ["sha256"]);
        assert_eq!(upload.max_file_size, 0);

        assert!(messages[1].exact);
        assert_eq!(
            messages[1].compression.as_ref().expect("a choice").enabled,
            Some(false)
        );
        assert_eq!(
            messages[1].response_headers.as_ref().expect("rules").set[0].name,
            "Cache-Control"
        );

        assert_eq!(
            describe(&rules),
            "/api/v1/sites/*/*/deploys/ method post host Example.COM: max_body_size 100MB \
             request_deadline 10m upload raw precheck; /events exact: compression off \
             response_headers Cache-Control; /ingest: chunked_body stream \
             request_encoding decode"
        );
        assert_eq!(limits_of(&rules).len(), 1);
    }

    #[test]
    fn a_rule_that_says_too_little_or_cannot_be_ranked_is_refused() {
        for (text, wanted) in [
            (
                "[[requests]]\nmax_body_size = '1MB'\n",
                "needs paths, match or both",
            ),
            ("[[requests]]\npaths = ['/a']\n", "sets nothing"),
            (
                "[[requests]]\npaths = ['/a/**']\nmax_body_size = '1MB'\n",
                "one whole segment",
            ),
            (
                "[[requests]]\npaths = ['/a']\nprecheck = true\n",
                "precheck needs upload",
            ),
            (
                "[[requests]]\npaths = ['/a']\ncompression = { level = 'most' }\n",
                "compression",
            ),
            (
                "[[requests]]\npaths = ['/a']\nmax_body_size = '1MB'\n\
                 [[requests]]\npaths = ['/b', '/a/']\ntimeouts = { request_deadline = '5s' }\n",
                "another rule asks the same of /a",
            ),
            (
                "[[requests]]\nmatch = { method = ['GET'] }\nexact = true\nmax_body_size = '1MB'\n",
                "exact needs paths",
            ),
        ] {
            let error = messages(&rules(text)).unwrap_err();
            assert!(error.contains(wanted), "{text}: {error}");
        }

        // Rules that ask different things of one path are ranked, so
        // both stand.

        messages(&rules(
            "[[requests]]\npaths = ['/a']\nmax_body_size = '1MB'\n\
             [[requests]]\npaths = ['/a']\nmatch = { method = ['POST'] }\nmax_body_size = '9MB'\n\
             [[requests]]\npaths = ['/a']\nexact = true\nmax_body_size = '2MB'\n",
        ))
        .expect("checks");
    }
}
