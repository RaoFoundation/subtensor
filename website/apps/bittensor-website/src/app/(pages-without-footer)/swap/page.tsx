import type {Metadata} from 'next';
import {isTestDeployment, railsConfig} from './config';
import SwapPage from './SwapPage';

const test = isTestDeployment(railsConfig);

export const metadata: Metadata = {
  title: test ? 'Swap (TEST / unofficial)' : 'Swap',
  description: test
    ? 'Unofficial TEST deployment of the Bittensor rails bridge. Tokens have no value outside this trial.'
    : 'Buy canonical TAO, subnet alpha tokens and service credits with USDC from an Ethereum wallet. Every token is backed on Bittensor.',
  // Test hosts must not claim the official bittensor.com identity.
  ...(test
    ? {
        robots: {index: false, follow: false},
        alternates: {canonical: null},
        openGraph: {
          title: 'Swap (TEST / unofficial)',
          description:
            'Unofficial TEST deployment. Not the official Bittensor site. Do not send more than you are ready to lose.',
          siteName: 'Bittensor rails pilot (TEST)',
          images: [],
        },
        twitter: {
          card: 'summary',
          site: undefined,
          creator: undefined,
          title: 'Swap (TEST / unofficial)',
          description: 'Unofficial TEST deployment of the Bittensor rails.',
        },
      }
    : {
        alternates: {canonical: '/swap'},
      }),
};

export default function Page() {
  return <SwapPage />;
}
