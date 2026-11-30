// Replaces Monaco 0.57.0's vendored DOMPurify 3.4.15 with the pinned npm
// DOMPurify 3.4.18. build.mjs only resolves this shim for the exact Monaco
// import in esm/vs/base/browser/domSanitize.js; it is never a general alias.
export { default } from 'dompurify';
