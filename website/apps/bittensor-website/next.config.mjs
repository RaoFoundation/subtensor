import {createMDX} from 'fumadocs-mdx/next';
import {mkdirSync, readdirSync, readFileSync, writeFileSync} from 'node:fs';
import path from 'node:path';
import {fileURLToPath} from 'node:url';

const withMDX = createMDX();

// Keep in sync with CODE_ROOTS / exclusions in src/lib/code.ts.
const CODE_ROOTS = [
  'pallets',
  'runtime',
  'primitives',
  'common',
  'precompiles',
  'chain-extensions',
];
const EXCLUDED_DIRS = new Set(['tests', 'target']);
const EXCLUDED_FILES = new Set(['tests.rs', 'mock.rs', 'benchmarks.rs', 'benchmarking.rs']);

const appDir = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(appDir, '../../..');

/** Bundle the /code corpus so search.json does not walk the repo at request time. */
function writeCodeCorpus() {
  /** @type {Record<string, string>} */
  const corpus = {};
  function walk(dir) {
    for (const entry of readdirSync(dir, {withFileTypes: true})) {
      const abs = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        if (!EXCLUDED_DIRS.has(entry.name)) walk(abs);
      } else if (entry.name.endsWith('.rs') && !EXCLUDED_FILES.has(entry.name)) {
        corpus[path.relative(repoRoot, abs)] = readFileSync(abs, 'utf8');
      }
    }
  }
  for (const root of CODE_ROOTS) walk(path.join(repoRoot, root));
  const out = path.join(appDir, 'src/lib/generated/code-corpus.json');
  mkdirSync(path.dirname(out), {recursive: true});
  writeFileSync(out, JSON.stringify(corpus));
}

writeCodeCorpus();

const railsEnv = process.env.NEXT_PUBLIC_RAILS_ENV;
const isRailsTest = railsEnv === 'test' || railsEnv === 'mock';

/** @type {import('next').NextConfig} */
const nextConfig = {
  reactStrictMode: true,
  // The Cursor browser reaches this dev server as 127.0.0.1. Without this,
  // Next blocks the page scripts and the release page stays a blank white screen.
  allowedDevOrigins: ['127.0.0.1', 'localhost'],

  async headers() {
    const security = [
      {key: 'X-Content-Type-Options', value: 'nosniff'},
      {key: 'X-Frame-Options', value: 'DENY'},
      {key: 'Referrer-Policy', value: 'strict-origin-when-cross-origin'},
      {key: 'Permissions-Policy', value: 'camera=(), microphone=(), geolocation=()'},
      {
        key: 'Content-Security-Policy',
        value: [
          "default-src 'self'",
          "script-src 'self' 'unsafe-inline' 'unsafe-eval' https://vercel.live https://*.walletconnect.com https://*.walletconnect.org",
          "style-src 'self' 'unsafe-inline'",
          "img-src 'self' data: blob: https:",
          "font-src 'self' data:",
          "connect-src 'self' https: wss: http://127.0.0.1:* http://localhost:*",
          "frame-src 'self' https://verify.walletconnect.com https://verify.walletconnect.org https://*.walletconnect.com https://*.walletconnect.org",
          "frame-ancestors 'none'",
          "base-uri 'self'",
          "form-action 'self'",
        ].join('; '),
      },
    ];
    if (isRailsTest) {
      security.push({
        key: 'Strict-Transport-Security',
        value: 'max-age=63072000; includeSubDomains; preload',
      });
      security.push({key: 'X-Robots-Tag', value: 'noindex, nofollow'});
    }
    return [
      {
        source: '/swap',
        headers: security,
      },
      {
        source: '/swap/:path*',
        headers: security,
      },
      ...(isRailsTest
        ? [
            {
              source: '/:path*',
              headers: security,
            },
          ]
        : []),
    ];
  },

  async redirects() {
    return [
      // A test deployment of the rails (scripts/rails/pilot) serves the swap page, and
      // nothing else of the site is its subject.
      ...(process.env.NEXT_PUBLIC_RAILS_ENV === 'test'
        ? [{source: '/', destination: '/swap', permanent: false}]
        : []),
      // spec.bittensor.com: the Polkadot Vault onboarding shortcut — lands on
      // the guide section hosting the one-time chain-specs QR.
      {
        source: '/:path*',
        has: [{type: 'host', value: 'spec.bittensor.com'}],
        destination: 'https://www.bittensor.com/docs/guides/vault',
        permanent: false,
      },
      {
        source: '/documentation/:path*',
        destination: '/docs',
        permanent: true,
      },
      // Earlier collateral-era specs were squashed into the v436 release page;
      // v432 landed in the v431 monorepo release notes.
      {
        source: '/releases/v432-upgrade',
        destination: '/releases/v431-upgrade',
        permanent: true,
      },
      {
        source: '/releases/v434-upgrade',
        destination: '/releases/v436-upgrade',
        permanent: true,
      },
      {
        source: '/releases/v435-upgrade',
        destination: '/releases/v436-upgrade',
        permanent: true,
      },
      {
        source: '/scan/:path*',
        destination: 'https://taostats.io',
        permanent: true,
      },
      {
        source: '/scan',
        destination: 'https://taostats.io',
        permanent: true,
      },
      // Discord application install redirects
      {
        source: '/discord/install/raofoundation',
        destination: 'https://discord.com/oauth2/authorize?client_id=1575592378448871664',
        permanent: false,
      },
      {
        source: '/discord/install/subtensor',
        destination: 'https://discord.com/oauth2/authorize?client_id=1489892116204224542',
        permanent: false,
      },
      {
        source: '/discord/install/bittensor',
        destination: 'https://discord.com/oauth2/authorize?client_id=1584386983558520864',
        permanent: false,
      },
    ];
  },

  transpilePackages: ['@raofoundation/ui'],

  webpack(config) {
    config.module.rules.push({
      test: /\.glsl/,
      type: 'asset/source',
    });

    config.externals.push({
      'utf-8-validate': 'commonjs utf-8-validate',
      bufferutil: 'commonjs bufferutil',
    });

    // Grab the existing rule that handles SVG imports
    const fileLoaderRule = config.module.rules.find((rule) => rule.test?.test?.('.svg'));

    config.module.rules.push(
      // Reapply the existing rule, but only for svg imports ending in ?url
      {
        ...fileLoaderRule,
        test: /\.svg$/i,
        resourceQuery: /url/, // *.svg?url
      },
      // Convert all other *.svg imports to React components
      {
        test: /\.svg$/i,
        issuer: fileLoaderRule.issuer,
        resourceQuery: {not: [...fileLoaderRule.resourceQuery.not, /url/]}, // exclude if *.svg?url
        use: ['@svgr/webpack'],
      },
    );

    // Modify the file loader rule to ignore *.svg, since we have it handled now.
    fileLoaderRule.exclude = /\.svg$/i;

    return config;
  },
};

export default withMDX(nextConfig);
