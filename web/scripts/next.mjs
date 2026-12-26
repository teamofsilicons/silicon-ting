process.env.NEXT_TELEMETRY_DISABLED = '1';
// Development talks to a backend on this computer unless told otherwise.
if (process.argv[2] === 'dev') process.env.SILICON_TING_BACKEND_URL ||= 'http://127.0.0.1:8080';
await import('next/dist/bin/next');
