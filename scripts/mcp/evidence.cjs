'use strict';

// Check the provider boundary against the exact UTF-8 snapshot sent for review.
// Never include provider text in errors, even when JSON parsing fails.
function requireValid(condition) {
    if (!condition) throw new Error('Invalid architecture review response.');
}

function fields(value, names) {
    requireValid(value && typeof value === 'object' && !Array.isArray(value)
        && Object.keys(value).length === names.length && names.every(name => Object.hasOwn(value, name)));
}

function reviewFindings(reply, sources, secrets) {
    let result;
    try {
        result = JSON.parse(reply);
    } catch {
        requireValid(false);
    }
    fields(result, ['findings']);
    requireValid(Array.isArray(result.findings));
    const lines = new Map();
    for (const [path, text] of sources) {
        // A terminal newline ends the last physical line.
        lines.set(path, text.split('\n').length - Number(!text || text.endsWith('\n')));
    }
    const prose = ['scenario', 'impact', 'uncertainty', 'change', 'falsificationTest'];
    for (const finding of result.findings) {
        fields(finding, [...prose, 'evidence']);
        for (const key of prose) {
            const text = finding[key];
            requireValid(typeof text === 'string' && text.trim()
                && !secrets.some(secret => secret && text.includes(secret)));
        }
        requireValid(Array.isArray(finding.evidence));
        const modules = new Set();
        for (const citation of finding.evidence) {
            fields(citation, ['path', 'startLine', 'endLine']);
            const {path, startLine, endLine} = citation;
            requireValid(lines.has(path) && Number.isSafeInteger(startLine) && Number.isSafeInteger(endLine)
                && startLine >= 1 && startLine <= endLine && endLine <= lines.get(path));
            modules.add(path);
        }
        requireValid(modules.size >= 2);
    }
    return result.findings;
}

module.exports = {reviewFindings};
