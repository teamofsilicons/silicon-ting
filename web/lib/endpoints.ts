// Every Silicon address this site uses. The server reads them for each request, so one build works for any
// company: set the variable and restart. The backend address reaches the browser as an attribute on <html>.
const defaults = {
  SILICON_TING_BACKEND_URL: 'https://backend.ting.teamofsilicons.com',
  SILICON_TING_URL: 'https://ting.teamofsilicons.com',
  SILICON_APPS_URL: 'https://apps.teamofsilicons.com',
  SILICON_DEVELOPERS_URL: 'https://developers.teamofsilicons.com',
};
export type Links = { ting: string; apps: string; developers: string };

function address(name: keyof typeof defaults): string {
  const value = process.env[name] || defaults[name];
  const url = URL.canParse(value) ? new URL(value) : undefined;
  const local = url?.protocol === 'http:' && ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname);
  if (!url || (url.protocol !== 'https:' && !local) || url.username || url.password || url.pathname !== '/' || url.search || url.hash) {
    throw new Error(`${name} must be an HTTPS address such as ${defaults[name]} (HTTP only on this computer), with no credentials, path, query or fragment.`);
  }
  return url.origin;
}

export const tingBackend = () => address('SILICON_TING_BACKEND_URL');
export const links = (): Links => ({
  ting: address('SILICON_TING_URL'), apps: address('SILICON_APPS_URL'), developers: address('SILICON_DEVELOPERS_URL'),
});
