//! Error page templates (design specification section 4.12, ADR 0100).
//!
//! A custom error page given as a template is a MiniJinja template, and
//! this module is the one place one is compiled and rendered. The
//! controller and muructl compile each when configuration is applied, to
//! refuse what cannot be used, and the edge compiles the same text again
//! by the same function when it takes a snapshot, so a template that was
//! accepted compiles there too.
//!
//! A template is one self-contained text. It has the values of
//! [`VARIABLES`] and nothing else, the block tags of [`TAGS`], the filters
//! of [`FILTERS`] and the tests of [`TESTS`]; there are no functions, and
//! nothing that reads another template or a file. Rendering is bounded by
//! [`FUEL`] and [`RECURSION`].

use minijinja::machinery::{Token, tokenize};
use minijinja::syntax::SyntaxConfig;
use minijinja::{AutoEscape, Environment, Error, ErrorKind, UndefinedBehavior, context};

/// The largest template, in bytes.
pub const MAX_TEMPLATE_BYTES: usize = 64 * 1024;

/// The work one render may do, in MiniJinja's fuel: about one unit for
/// each instruction run and for each 64 bytes written or made.
pub const FUEL: u64 = 20_000;

/// How deeply the blocks and expressions of a template may nest.
pub const RECURSION: usize = 64;

/// The content type of a template that names none.
pub const DEFAULT_CONTENT_TYPE: &str = "text/html; charset=utf-8";

/// The values a template has, by name.
pub const VARIABLES: &[&str] = &[
    "status",
    "title",
    "reason",
    "description",
    "request_id",
    "retry_after",
    "host",
    "path",
    "method",
    "scheme",
    "query",
    "url",
    "app",
    "release",
];

/// The block tags a template may use, each with the tag that ends it.
/// `raw` is here for the list's readers: the lexer takes a raw block
/// whole, so the check below never sees its tag.
pub const TAGS: &[&str] = &["if", "for", "set", "with", "filter", "raw"];

/// The filters a template may use.
pub const FILTERS: &[&str] = &[
    "capitalize",
    "e",
    "escape",
    "int",
    "length",
    "lower",
    "replace",
    "string",
    "title",
    "trim",
    "upper",
    "urlencode",
];

/// The tests a template may use after `is`.
pub const TESTS: &[&str] = &["endingwith", "none", "startingwith"];

/// The name the one template of an environment goes by. It appears in no
/// message.
const NAME: &str = "page";

/// The words that continue or end a block of [`TAGS`].
const CONTINUATIONS: &[&str] = &[
    "elif",
    "else",
    "endif",
    "endfor",
    "endset",
    "endwith",
    "endfilter",
];

/// Whether a content type is HTML, which is when a template's values are
/// escaped.
pub fn is_html(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("text/html"))
}

/// What a template is rendered with: the error and the request it
/// answers. The traceback of development mode, the client's address and
/// the request's headers are not here, and no template sees them.
#[derive(Debug, Clone, Copy)]
pub struct Values<'a> {
    /// The response's status, a number.
    pub status: u16,
    /// The status's standard phrase, such as Not Found.
    pub title: &'a str,
    /// The reason, such as no_route.
    pub reason: &'a str,
    /// One sentence saying what happened.
    pub description: &'a str,
    /// The request identifier.
    pub request_id: &'a str,
    /// The seconds of the response's Retry-After, when it has one.
    pub retry_after: Option<u32>,
    /// The host the client asked for, without a port.
    pub host: &'a str,
    /// The path the client asked for.
    pub path: &'a str,
    /// The request's method.
    pub method: &'a str,
    /// http or https.
    pub scheme: &'a str,
    /// The query string without its question mark, empty when the
    /// request has none.
    pub query: &'a str,
    /// The whole address the client asked for.
    pub url: &'a str,
    /// The application, once the request has been given to one.
    pub app: Option<&'a str>,
    /// The application's release, once the request has been given to one.
    pub release: Option<&'a str>,
}

impl Values<'_> {
    /// Values to try a template with when it is compiled: with every
    /// value that may be absent given, or with none of them.
    fn sample(full: bool) -> Self {
        Values {
            status: 503,
            title: "Service Unavailable",
            reason: "maintenance",
            description: "The application is in maintenance.",
            request_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV",
            retry_after: full.then_some(60),
            host: "www.example.com",
            path: "/orders/42",
            method: "GET",
            scheme: "https",
            query: if full { "page=2" } else { "" },
            url: if full {
                "https://www.example.com/orders/42?page=2"
            } else {
                "https://www.example.com/orders/42"
            },
            app: full.then_some("shop"),
            release: full.then_some("r1"),
        }
    }
}

/// A compiled error page template.
#[derive(Debug)]
pub struct Template {
    /// Boxed, an environment being large and a template one of several
    /// kinds of page.
    environment: Box<Environment<'static>>,
}

impl Template {
    /// Compile a template, whose values are escaped for HTML when `html`
    /// is set. The text is refused, with the line where there is one,
    /// when it is too large, is not well formed, uses a tag, filter or
    /// test a page does not have, names a value a page does not have, or
    /// cannot be rendered with sample values.
    pub fn compile(source: &str, html: bool) -> Result<Self, String> {
        if source.len() > MAX_TEMPLATE_BYTES {
            return Err(format!(
                "the template is {} bytes, and the most is {MAX_TEMPLATE_BYTES}",
                source.len()
            ));
        }

        check_tokens(source)?;

        let mut environment = environment(html);
        environment
            .add_template_owned(NAME, source.to_owned())
            .map_err(|error| describe(&error))?;
        let template = Self {
            environment: Box::new(environment),
        };

        template.check_variables(source)?;

        // What the checks above cannot see, such as a filter given a
        // value it does not take, is found by rendering.

        for full in [true, false] {
            template.render(&Values::sample(full))?;
        }

        Ok(template)
    }

    /// Render the page for one error.
    pub fn render(&self, values: &Values<'_>) -> Result<String, String> {
        let context = context! {
            status => values.status,
            title => values.title,
            reason => values.reason,
            description => values.description,
            request_id => values.request_id,
            retry_after => values.retry_after,
            host => values.host,
            path => values.path,
            method => values.method,
            scheme => values.scheme,
            query => values.query,
            url => values.url,
            app => values.app,
            release => values.release,
        };

        self.environment
            .get_template(NAME)
            .and_then(|template| template.render(context))
            .map_err(|error| describe(&error))
    }

    /// Refuse a name the template looks up that is not one of
    /// [`VARIABLES`]. The analysis is of the whole text, so a name used
    /// only in a branch is found, and a name the template sets itself,
    /// by `set`, `with` or `for`, is not one it looks up.
    fn check_variables(&self, source: &str) -> Result<(), String> {
        let Ok(template) = self.environment.get_template(NAME) else {
            return Ok(());
        };

        let mut unknown: Vec<String> = template
            .undeclared_variables(false)
            .into_iter()
            .filter(|name| !VARIABLES.contains(&name.as_str()))
            .collect();
        unknown.sort_by_key(|name| line_of(source, name));

        match unknown.first() {
            Some(name) => Err(format!(
                "{}{name} is not a value a page has, which are {}",
                at(line_of(source, name)),
                VARIABLES.join(", ")
            )),
            None => Ok(()),
        }
    }
}

/// The environment of one template: nothing but the filters and tests
/// named above, no functions, no loader, strict about a value that is
/// not there, and bounded.
fn environment(html: bool) -> Environment<'static> {
    use minijinja::{filters, tests};

    let mut environment = Environment::empty();

    environment.set_debug(false);
    environment.set_undefined_behavior(UndefinedBehavior::Strict);
    environment.set_fuel(Some(FUEL));
    environment.set_recursion_limit(RECURSION);
    environment.set_auto_escape_callback(move |_| {
        if html {
            AutoEscape::Html
        } else {
            AutoEscape::None
        }
    });

    // A value that is none is written as nothing, so a page may write
    // one without asking first whether it is there.

    environment.set_formatter(|out, state, value| {
        if value.is_none() {
            return Ok(());
        }

        minijinja::escape_formatter(out, state, value)
    });

    environment.add_filter("capitalize", filters::capitalize);
    environment.add_filter("e", filters::escape);
    environment.add_filter("escape", filters::escape);
    environment.add_filter("int", filters::int);
    environment.add_filter("length", filters::length);
    environment.add_filter("lower", filters::lower);
    environment.add_filter("replace", filters::replace);
    environment.add_filter("string", filters::string);
    environment.add_filter("title", filters::title);
    environment.add_filter("trim", filters::trim);
    environment.add_filter("upper", filters::upper);
    environment.add_filter("urlencode", filters::urlencode);

    environment.add_test("endingwith", tests::is_endingwith);
    environment.add_test("none", tests::is_none);
    environment.add_test("startingwith", tests::is_startingwith);

    environment
}

/// Refuse a block tag, a filter or a test a page does not have, wherever
/// in the text it is, since MiniJinja itself reports an unknown filter or
/// test only when the expression using it is reached.
fn check_tokens(source: &str) -> Result<(), String> {
    let mut before: [Option<Token<'_>>; 2] = [None, None];

    for item in tokenize(source, false, SyntaxConfig::default()) {
        let (token, span) = item.map_err(|error| describe(&error))?;
        let line = Some(usize::from(span.start_line));

        if let Token::Ident(name) = token {
            match &before {
                [_, Some(Token::BlockStart)]
                    if !TAGS.contains(&name) && !CONTINUATIONS.contains(&name) =>
                {
                    return Err(format!(
                        "{}{{% {name} %}} is not a tag a page has, which are {}",
                        at(line),
                        TAGS.join(", ")
                    ));
                }
                [_, Some(Token::Pipe)]
                | [Some(Token::BlockStart), Some(Token::Ident("filter"))]
                    if !FILTERS.contains(&name) =>
                {
                    return Err(format!(
                        "{}{name} is not a filter a page has, which are {}",
                        at(line),
                        FILTERS.join(", ")
                    ));
                }
                [_, Some(Token::Ident("is"))] if name != "not" && !TESTS.contains(&name) => {
                    return Err(not_a_test(line, name));
                }
                [Some(Token::Ident("is")), Some(Token::Ident("not"))] if !TESTS.contains(&name) => {
                    return Err(not_a_test(line, name));
                }
                _ => {}
            }
        }

        let [_, last] = before;
        before = [last, Some(token)];
    }

    Ok(())
}

fn not_a_test(line: Option<usize>, name: &str) -> String {
    format!(
        "{}{name} is not a test a page has, which are {}",
        at(line),
        TESTS.join(", ")
    )
}

/// The line a name is first looked up on: where it stands as a word of
/// its own, not as an attribute or a filter.
fn line_of(source: &str, name: &str) -> Option<usize> {
    let mut before = None;

    for (token, span) in tokenize(source, false, SyntaxConfig::default()).flatten() {
        if matches!(token, Token::Ident(word) if word == name)
            && !matches!(before, Some(Token::Dot | Token::Pipe))
        {
            return Some(usize::from(span.start_line));
        }

        before = Some(token);
    }

    None
}

/// The start of a message about a line, when the line is known.
fn at(line: Option<usize>) -> String {
    line.map(|line| format!("line {line}: "))
        .unwrap_or_default()
}

/// A MiniJinja error as one line: where, what kind, and its detail.
fn describe(error: &Error) -> String {
    let what = match error.kind() {
        ErrorKind::OutOfFuel => "rendering took more work than a page is allowed".to_owned(),
        kind => match error.detail() {
            Some(detail) => format!("{kind}: {detail}"),
            None => kind.to_string(),
        },
    };

    format!("{}{what}", at(error.line()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values() -> Values<'static> {
        Values {
            status: 404,
            title: "Not Found",
            reason: "no_route",
            description: "Nothing <here>.",
            request_id: "01ARZ3",
            retry_after: None,
            host: "shop.example.com",
            path: "/a<b>",
            method: "POST",
            scheme: "https",
            query: "q=1&r=2",
            url: "https://shop.example.com:8443/a<b>?q=1&r=2",
            app: None,
            release: None,
        }
    }

    fn render(source: &str, html: bool, values: &Values<'_>) -> String {
        Template::compile(source, html)
            .unwrap_or_else(|error| panic!("{source}: {error}"))
            .render(values)
            .unwrap()
    }

    #[test]
    fn every_value_is_given_and_an_absent_one_is_none() {
        let all = "{{ status }}|{{ title }}|{{ reason }}|{{ description }}|{{ request_id }}|\
                   {{ retry_after }}|{{ host }}|{{ path }}|{{ method }}|{{ scheme }}|{{ query }}|\
                   {{ url }}|{{ app }}|{{ release }}";
        assert_eq!(all.matches("{{").count(), VARIABLES.len());

        assert_eq!(
            render(all, false, &values()),
            "404|Not Found|no_route|Nothing <here>.|01ARZ3||shop.example.com|/a<b>|POST|https|\
             q=1&r=2|https://shop.example.com:8443/a<b>?q=1&r=2||"
        );

        let chosen = Values {
            retry_after: Some(30),
            app: Some("shop"),
            release: Some("r7"),
            ..values()
        };
        let branches = "{% if retry_after %}in {{ retry_after }}s{% endif %} \
                        {% if app %}{{ app }}@{{ release }}{% else %}nothing chosen{% endif %} \
                        {% if status == 404 and reason == 'no_route' %}lost{% endif %}";
        assert_eq!(render(branches, true, &chosen), "in 30s shop@r7 lost");
        assert_eq!(render(branches, true, &values()), " nothing chosen lost");
    }

    #[test]
    fn values_are_escaped_in_an_html_page_alone() {
        let html = render("<p>{{ path }} {{ description }}</p>", true, &values());
        assert_eq!(html, "<p>&#x2f;a&lt;b&gt; Nothing &lt;here&gt;.</p>");
        let text = render("{{ path }} {{ description }}", false, &values());
        assert_eq!(text, "/a<b> Nothing <here>.");

        assert!(is_html(DEFAULT_CONTENT_TYPE));
        assert!(is_html("Text/HTML"));
        assert!(!is_html("text/plain; charset=utf-8"));
        assert!(!is_html("application/json"));
    }

    #[test]
    fn braces_are_text_and_the_listed_filters_tests_and_tags_work() {
        assert_eq!(
            render("body { color: red } {status} {{ status }}", true, &values()),
            "body { color: red } {status} 404"
        );
        assert_eq!(
            render(
                "{# a comment #}{{ title|upper }} {{ app }}{{ title|capitalize|trim }} \
                 {{ query|urlencode }} {{ path|length }} {{ reason|replace('_', ' ')|title }}\
                 {% if path is startingwith('/a') and retry_after is none %} yes{% endif %}\
                 {% set where = host ~ path %}{% with n = 2 %} {{ where|lower }}{{ n }}{% endwith %}\
                 {% for part in ['x', 'y'] %}{{ loop.index }}{{ part }}{% endfor %}\
                 {% filter upper %}shout{% endfilter %}{% raw %}{{ kept }}{% endraw %}",
                false,
                &values()
            ),
            "NOT FOUND Not found q%3D1%26r%3D2 5 No Route yes shop.example.com/a<b>2\
             1x2ySHOUT{{ kept }}"
        );

        // Every filter and test the lists name is one the environment has.

        let environment = environment(false);

        for source in FILTERS
            .iter()
            .map(|name| format!("{{{{ 1|{name} }}}}"))
            .chain(TESTS.iter().map(|name| format!("{{{{ 1 is {name} }}}}")))
        {
            let kind = environment.render_str(&source, ()).err().map(|e| e.kind());
            assert!(
                !matches!(
                    kind,
                    Some(ErrorKind::UnknownFilter | ErrorKind::UnknownTest)
                ),
                "{source}"
            );
        }
    }

    #[test]
    fn what_a_page_does_not_have_is_refused_with_its_line() {
        for (source, expected) in [
            ("{{ status }", "line 1: syntax error"),
            ("one\n{% if status %}\nthree", "line 2: syntax error"),
            (
                "one\n{{ status }}\n{{ statu }}",
                "line 3: statu is not a value a page has, which are status, title",
            ),
            (
                "{% if retry_after %}\n{{ detail }}\n{% endif %}",
                "line 2: detail is not a value a page has",
            ),
            ("{{ range(3) }}", "line 1: range is not a value a page has"),
            ("{{ client_address }}", "client_address is not a value"),
            ("{{ headers }}", "headers is not a value"),
            (
                "\n{% include 'other' %}",
                "line 2: {% include %} is not a tag a page has, which are if, for, set",
            ),
            ("{% extends 'base' %}", "{% extends %} is not a tag"),
            ("{% import 'm' as m %}", "{% import %} is not a tag"),
            ("{% from 'm' import x %}", "{% from %} is not a tag"),
            ("{%- macro m() %}{% endmacro %}", "{% macro %} is not a tag"),
            ("{% block b %}{% endblock %}", "{% block %} is not a tag"),
            ("{% autoescape false %}{% endautoescape %}", "is not a tag"),
            (
                "{% if app %}\n{{ path|safe }}{% endif %}",
                "line 2: safe is not a filter a page has, which are capitalize",
            ),
            ("{% filter safe %}{% endfilter %}", "safe is not a filter"),
            ("{{ app|default('x') }}", "default is not a filter"),
            (
                "{% if status is odd %}{% endif %}",
                "line 1: odd is not a test a page has, which are endingwith, none, startingwith",
            ),
            (
                "{% if app is not defined %}{% endif %}",
                "defined is not a test",
            ),
            ("{{ status.code }}", "line 1: undefined value"),
            ("{{ title|int }}", "line 1: invalid operation"),
        ] {
            let error = Template::compile(source, true).unwrap_err();
            assert!(error.contains(expected), "{source}: {error}");
        }

        let large = "x".repeat(MAX_TEMPLATE_BYTES + 1);
        let error = Template::compile(&large, true).unwrap_err();
        assert_eq!(error, "the template is 65537 bytes, and the most is 65536");
        assert!(Template::compile(&large[1..], true).is_ok());
    }

    #[test]
    fn a_render_is_bounded_and_a_failure_is_an_error() {
        // The samples a template is tried with have a short path, so
        // this one is accepted and runs out of fuel on a long one.

        let template = Template::compile(
            "{% for a in path %}{% for b in path %}{% for c in path %}.{% endfor %}{% endfor %}{% endfor %}",
            false,
        )
        .unwrap();
        let path = "/".repeat(200);
        let error = template
            .render(&Values {
                path: &path,
                ..values()
            })
            .unwrap_err();
        assert!(
            error.contains("rendering took more work than a page is allowed"),
            "{error}"
        );

        let nested = format!("{}1{}", "(".repeat(200), ")".repeat(200));
        assert!(Template::compile(&format!("{{{{ {nested} }}}}"), false).is_err());
    }
}
