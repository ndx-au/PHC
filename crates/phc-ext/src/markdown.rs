//! Optional CommonMark XML 1.0 conversion extension backed by `comrak`.
//!
//! Enabled via `--features markdown-xml`. Emits CommonMark XML 1.0
//! (`http://commonmark.org/xml/1.0`) without DOCTYPE declarations so output
//! pipes directly into `DOMDocument`, `DOMXPath`, and `XSLTProcessor`.

use comrak::nodes::NodeValue;
use comrak::{Arena, Options, format_xml, parse_document};
use phc_value::{ArrayKey, PhpArray, PhpValue};
use phc_vm::{CallContext, ExtensionRegistry, RequestIsolate, VmSignal};

use crate::{arg_array, arg_str, str_val, value_error};

/// Register `phc_markdown_to_xml()` and `phc_markdown_to_dom()`.
pub fn register(reg: &mut ExtensionRegistry) {
    reg.register_function("phc_markdown_to_xml", phc_markdown_to_xml);
    reg.register_function("phc_markdown_to_dom", phc_markdown_to_dom);
}

#[derive(Debug, Default)]
struct MarkdownOptions {
    gfm: bool,
    sourcepos: bool,
    unsafe_html: bool,
    front_matter_delimiter: Option<String>,
}

fn parse_options(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    fname: &str,
) -> Result<MarkdownOptions, VmSignal> {
    let mut opts = MarkdownOptions::default();
    if ctx.arg(1).is_none() || matches!(ctx.arg(1), Some(PhpValue::Null)) {
        return Ok(opts);
    }
    let arr: std::sync::Arc<PhpArray> = arg_array(iso, ctx, 1, fname)?;
    for (k, v) in arr.iter() {
        let key: &str = match &k {
            ArrayKey::Str(s) => s.as_str().unwrap_or_default(),
            ArrayKey::Int(_) => continue,
        };
        match key {
            "gfm" => opts.gfm = v.to_bool(),
            "sourcepos" => opts.sourcepos = v.to_bool(),
            "unsafe_html" => opts.unsafe_html = v.to_bool(),
            "front_matter_delimiter" => match v {
                PhpValue::Null => opts.front_matter_delimiter = None,
                other => {
                    let s = other.to_php_string();
                    if s.is_empty() {
                        opts.front_matter_delimiter = None;
                    } else {
                        opts.front_matter_delimiter = Some(s);
                    }
                }
            },
            unknown => {
                return Err(value_error(
                    iso,
                    &format!("{fname}(): Unknown option \"{unknown}\""),
                ));
            }
        }
    }
    Ok(opts)
}

/// Remove `HtmlBlock` and `HtmlInline` nodes from the AST when `unsafe_html` is disabled.
fn strip_raw_html_nodes<'a>(node: &'a comrak::nodes::AstNode<'a>) {
    let mut child_opt = node.first_child();
    while let Some(child) = child_opt {
        let next = child.next_sibling();
        let is_raw_html = matches!(
            child.data.borrow().value,
            NodeValue::HtmlBlock(_) | NodeValue::HtmlInline(_)
        );
        if is_raw_html {
            child.detach();
        } else {
            strip_raw_html_nodes(child);
        }
        child_opt = next;
    }
}

/// Strip the `<!DOCTYPE document SYSTEM "CommonMark.dtd">` declaration emitted by
/// `comrak::format_xml` so the resulting XML pipes cleanly into `DOMDocument` and
/// `XSLTProcessor` without tripping PHC's XXE/DOCTYPE guard.
fn strip_commonmark_doctype(xml: String) -> String {
    if let Some(start) = xml.find("<!DOCTYPE ")
        && let Some(rel_end) = xml[start..].find('>')
    {
        let mut end = start + rel_end + 1;
        if xml[end..].starts_with('\n') {
            end += 1;
        }
        let mut out = String::with_capacity(xml.len().saturating_sub(end - start));
        out.push_str(&xml[..start]);
        out.push_str(&xml[end..]);
        return out;
    }
    xml
}

fn render_markdown_to_xml(
    iso: &mut RequestIsolate,
    markdown: &str,
    opts: &MarkdownOptions,
    fname: &str,
) -> Result<String, VmSignal> {
    // Charge input bytes upfront so oversized Markdown hits memory_limit before
    // building a large comrak AST.
    iso.reserve_native(markdown.len())?;

    let mut comrak_opts = Options::default();
    if opts.gfm {
        comrak_opts.extension.strikethrough = true;
        comrak_opts.extension.table = true;
        comrak_opts.extension.autolink = true;
        comrak_opts.extension.tasklist = true;
    }
    if let Some(ref delim) = opts.front_matter_delimiter {
        comrak_opts.extension.front_matter_delimiter = Some(delim.clone());
    }
    comrak_opts.render.sourcepos = opts.sourcepos;
    comrak_opts.render.r#unsafe = opts.unsafe_html;

    let arena = Arena::new();
    let root = parse_document(&arena, markdown, &comrak_opts);

    if !opts.unsafe_html {
        strip_raw_html_nodes(root);
    }

    let mut xml = String::new();
    format_xml(root, &comrak_opts, &mut xml)
        .map_err(|e| value_error(iso, &format!("{fname}(): XML formatting failed: {e}")))?;

    let xml = strip_commonmark_doctype(xml);

    // Charge the emitted XML buffer against the isolate's native memory budget.
    iso.reserve_native(xml.len())?;

    Ok(xml)
}

/// `phc_markdown_to_xml(string $markdown, array $options = []): string`
fn phc_markdown_to_xml(
    iso: &mut RequestIsolate,
    ctx: &mut CallContext,
) -> Result<PhpValue, VmSignal> {
    let markdown = arg_str(iso, ctx, 0)?;
    let opts = parse_options(iso, ctx, "phc_markdown_to_xml")?;
    let xml = render_markdown_to_xml(iso, &markdown, &opts, "phc_markdown_to_xml")?;
    Ok(str_val(xml))
}

/// `phc_markdown_to_dom(string $markdown, array $options = []): DOMDocument`
fn phc_markdown_to_dom(
    iso: &mut RequestIsolate,
    ctx: &mut CallContext,
) -> Result<PhpValue, VmSignal> {
    let markdown = arg_str(iso, ctx, 0)?;
    let opts = parse_options(iso, ctx, "phc_markdown_to_dom")?;
    let xml = render_markdown_to_xml(iso, &markdown, &opts, "phc_markdown_to_dom")?;
    crate::xml::new_dom_document_from_xml(iso, &xml, None)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    fn run(src: &str) -> String {
        let reg = Arc::new(crate::default_registry());
        let mut iso = phc_vm::RequestIsolate::new(reg, phc_vm::ScriptCache::new());
        iso.is_cli = true;
        iso.display_errors = false;
        let outcome = iso.execute_source(src, None);
        let out = String::from_utf8_lossy(&iso.take_output()).into_owned();
        assert!(
            outcome.fatal.is_none(),
            "fatal: {:?}\noutput: {out}",
            outcome.fatal
        );
        assert!(
            outcome.uncaught.is_none(),
            "uncaught: {:?}\noutput: {out}",
            outcome.uncaught
        );
        out
    }

    #[test]
    fn commonmark_xml_basic_and_no_doctype() {
        let out = run(r##"<?php
        $xml = phc_markdown_to_xml("# Hello\n\nWorld with *emphasis*.\n");
        echo (str_contains($xml, 'xmlns="http://commonmark.org/xml/1.0"') ? 'ns=1' : 'ns=0') . '|';
        echo (str_contains($xml, '<!DOCTYPE') ? 'dt=1' : 'dt=0') . '|';
        echo (str_contains($xml, '<heading level="1">') ? 'h1=1' : 'h1=0') . '|';
        echo (str_contains($xml, '<emph>') ? 'em=1' : 'em=0');
        "##);
        assert_eq!(out, "ns=1|dt=0|h1=1|em=1");
    }

    #[test]
    fn gfm_sourcepos_and_front_matter_options() {
        let out = run(r##"<?php
        $md = "---\ntitle: Demo\n---\n\n| A | B |\n| - | - |\n| 1 | 2 |\n\n~~gone~~\n\n- [x] done\n";
        $xml = phc_markdown_to_xml($md, [
            'gfm' => true,
            'sourcepos' => true,
            'front_matter_delimiter' => '---',
        ]);
        echo (str_contains($xml, '<table') ? 'tbl=1' : 'tbl=0') . '|';
        echo (str_contains($xml, '<strikethrough') ? 'del=1' : 'del=0') . '|';
        echo (str_contains($xml, 'sourcepos="') ? 'sp=1' : 'sp=0') . '|';
        echo (str_contains($xml, '<frontmatter') ? 'fm=1' : 'fm=0');
        "##);
        assert_eq!(out, "tbl=1|del=1|sp=1|fm=1");
    }

    #[test]
    fn known_bad_raw_html_stripped_by_default() {
        let out = run(r##"<?php
        $md = "Hello\n\n<script>alert(1)</script>\n\nInline <div>bad</div> end.\n";
        $safe = phc_markdown_to_xml($md);
        echo (str_contains($safe, 'alert(1)') ? 'script=1' : 'script=0') . '|';
        echo (str_contains($safe, '<html_block') ? 'hb=1' : 'hb=0') . '|';
        echo (str_contains($safe, '<html_inline') ? 'hi=1' : 'hi=0') . '|';

        $unsafe = phc_markdown_to_xml($md, ['unsafe_html' => true]);
        echo (str_contains($unsafe, '<html_block') ? 'uhb=1' : 'uhb=0') . '|';
        echo (str_contains($unsafe, '<html_inline') ? 'uhi=1' : 'uhi=0');
        "##);
        assert_eq!(out, "script=0|hb=0|hi=0|uhb=1|uhi=1");
    }

    #[test]
    fn known_bad_oversized_markdown_hits_memory_limit_cleanly() {
        let reg = Arc::new(crate::default_registry());
        let mut iso = phc_vm::RequestIsolate::new(reg, phc_vm::ScriptCache::new());
        iso.is_cli = true;
        iso.display_errors = false;
        iso.limits.max_memory_bytes = 128 * 1024;

        let outcome = iso.execute_source(
            r##"<?php
            $big = str_repeat("# Heading\n\nParagraph text.\n\n", 10000);
            phc_markdown_to_xml($big);
            echo "UNREACHABLE";
            "##,
            None,
        );
        let out = String::from_utf8_lossy(&iso.take_output()).into_owned();
        assert_eq!(out, "");
        let fatal = outcome
            .fatal
            .expect("oversized markdown must hit memory_limit");
        assert!(
            fatal.to_lowercase().contains("memory"),
            "expected memory limit fatal, got: {fatal}"
        );
    }

    #[test]
    fn dom_and_domxpath_querying() {
        let out = run(r##"<?php
        $dom = phc_markdown_to_dom("# Title\n\nFirst paragraph.\n\n## Sub\n\nSecond.\n");
        echo ($dom instanceof DOMDocument ? 'dom=1' : 'dom=0') . '|';
        $xp = new DOMXPath($dom);
        $xp->registerNamespace('cm', 'http://commonmark.org/xml/1.0');
        $headings = $xp->query('//cm:heading');
        echo 'h=' . $headings->length . '|';
        echo 't=' . $xp->evaluate('string(//cm:heading[@level="1"]/cm:text)');
        "##);
        assert_eq!(out, "dom=1|h=2|t=Title");
    }

    #[cfg(feature = "xsl3")]
    #[test]
    fn dom_pipes_cleanly_into_xslt_processor() {
        let out = run(r##"<?php
        $dom = phc_markdown_to_dom("# Hello World\n\nA **bold** test.\n");
        $xsl = new DOMDocument();
        $xsl->loadXML('<?xml version="1.0" encoding="UTF-8"?>
        <xsl:stylesheet version="1.0"
            xmlns:xsl="http://www.w3.org/1999/XSL/Transform"
            xmlns:cm="http://commonmark.org/xml/1.0"
            exclude-result-prefixes="cm">
          <xsl:output method="xml" omit-xml-declaration="yes"/>
          <xsl:template match="/cm:document">
            <article><xsl:apply-templates/></article>
          </xsl:template>
          <xsl:template match="cm:heading[@level=1]">
            <h1><xsl:value-of select="."/></h1>
          </xsl:template>
          <xsl:template match="cm:paragraph">
            <p><xsl:apply-templates/></p>
          </xsl:template>
          <xsl:template match="cm:strong">
            <strong><xsl:value-of select="."/></strong>
          </xsl:template>
          <xsl:template match="cm:text">
            <xsl:value-of select="."/>
          </xsl:template>
        </xsl:stylesheet>');
        $proc = new XSLTProcessor();
        $proc->importStylesheet($xsl);
        echo trim($proc->transformToXml($dom)) . '|';
        $outDoc = $proc->transformToDoc($dom);
        echo ($outDoc instanceof DOMDocument ? 'outdom=1' : 'outdom=0');
        "##);
        assert_eq!(
            out,
            "<article><h1>Hello World</h1><p>A <strong>bold</strong> test.</p></article>|outdom=1"
        );
    }

    #[cfg(feature = "xsl3")]
    #[test]
    fn preserves_xml_space_around_inline_elements() {
        let out = run(r##"<?php
        $dom = phc_markdown_to_dom("Some *text* and `code` here.\n");
        $saved = $dom->saveXML();
        echo (str_contains($saved, 'Some ') ? 'save=1' : 'save=0') . '|';
        $xsl = new DOMDocument();
        $xsl->loadXML('<?xml version="1.0" encoding="UTF-8"?>
        <xsl:stylesheet version="3.0"
            xmlns:xsl="http://www.w3.org/1999/XSL/Transform"
            xmlns:cm="http://commonmark.org/xml/1.0"
            exclude-result-prefixes="cm">
          <xsl:output method="html"/>
          <xsl:template match="/cm:document"><xsl:apply-templates/></xsl:template>
          <xsl:template match="cm:paragraph"><p><xsl:apply-templates/></p></xsl:template>
          <xsl:template match="cm:emph"><em><xsl:apply-templates/></em></xsl:template>
          <xsl:template match="cm:code"><code><xsl:apply-templates/></code></xsl:template>
          <xsl:template match="cm:text"><xsl:value-of select="."/></xsl:template>
        </xsl:stylesheet>');
        $proc = new XSLTProcessor();
        $proc->importStylesheet($xsl);
        echo trim($proc->transformToXml($dom));
        "##);
        assert_eq!(
            out,
            "save=1|<p>Some <em>text</em> and <code>code</code> here.</p>"
        );
    }
}
