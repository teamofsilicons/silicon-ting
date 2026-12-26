import type { NextConfig } from 'next';

// Pages only. The browser calls the backend at its own address (lib/endpoints.ts); nothing here forwards to it.
// proxy.ts adds the Content-Security-Policy, which differs for each request.
const config: NextConfig = {
  turbopack: { root: process.cwd() },
  poweredByHeader: false,
  // The site has no images to resize, so that service stays off.
  images: { unoptimized: true },
  async headers() {
    return [{
      source: '/:path*',
      headers: [
        { key: 'Strict-Transport-Security', value: 'max-age=31536000' },
        { key: 'X-Content-Type-Options', value: 'nosniff' },
        { key: 'Referrer-Policy', value: 'strict-origin-when-cross-origin' },
        { key: 'X-Frame-Options', value: 'DENY' },
        { key: 'Permissions-Policy', value: 'camera=(), microphone=(), geolocation=()' },
      ],
    }];
  },
};
export default config;
