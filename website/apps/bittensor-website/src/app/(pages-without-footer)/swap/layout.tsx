import type {Metadata, Viewport} from 'next';
import {isTestDeployment, railsConfig} from './config';

const test = isTestDeployment(railsConfig);

/**
 * Own the swap page's identity on test / mock builds: no official canonical, no
 * @bittensor twitter tags, noindex, distinct title.
 */
export const metadata: Metadata = test
  ? {
      title: {absolute: 'Swap (TEST / unofficial)'},
      description:
        'Unofficial TEST deployment of the Bittensor rails. Tokens have no value outside this trial.',
      robots: {index: false, follow: false, googleBot: {index: false, follow: false}},
      openGraph: {
        title: 'Swap (TEST / unofficial)',
        description: 'Unofficial TEST deployment. Not the official Bittensor site.',
        siteName: 'Bittensor rails pilot (TEST)',
        url: undefined,
        images: [],
      },
      twitter: {
        card: 'summary',
        title: 'Swap (TEST / unofficial)',
        description: 'Unofficial TEST deployment of the Bittensor rails.',
        // Explicit empty strings override the root layout's @bittensor tags.
        site: '',
        creator: '',
        images: [],
      },
      icons: {
        icon: '/swap-test-favicon.svg',
      },
    }
  : {
      title: 'Swap',
    };

export const viewport: Viewport = {
  width: 'device-width',
  initialScale: 1,
  themeColor: test ? '#d93737' : '#ffffff',
};

export default function SwapLayout({children}: {children: React.ReactNode}) {
  return children;
}
