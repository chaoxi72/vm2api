import { type SVGProps } from 'react'
import { cn } from '@/lib/utils'

export function Logo({ className, ...props }: SVGProps<SVGSVGElement>) {
  return (
    <svg
      id='cliproxyapi-brand-logo'
      viewBox='0 0 48 48'
      xmlns='http://www.w3.org/2000/svg'
      fill='none'
      className={cn('size-6', className)}
      {...props}
    >
      <title>CLIProxyApi</title>
      <defs>
        <filter id='cliproxyapi-glow' x='-30%' y='-30%' width='160%' height='160%'>
          <feGaussianBlur in='SourceGraphic' stdDeviation='2' result='blur' />
          <feMerge>
            <feMergeNode in='blur' />
            <feMergeNode in='SourceGraphic' />
          </feMerge>
        </filter>
        <linearGradient id='cliproxyapi-cyan' x1='0%' y1='0%' x2='100%' y2='100%'>
          <stop offset='0%' stopColor='#00f0ff' />
          <stop offset='100%' stopColor='#0099ff' />
        </linearGradient>
      </defs>

      <rect
        x='6'
        y='6'
        width='36'
        height='36'
        rx='11'
        stroke='url(#cliproxyapi-cyan)'
        strokeWidth='2.5'
        opacity='0.8'
      />
      <path
        d='M32 14H22c-5.5 0-10 4.5-10 10s4.5 10 10 10h10'
        stroke='currentColor'
        strokeWidth='4.5'
        strokeLinecap='round'
        filter='url(#cliproxyapi-glow)'
      />
      <circle cx='34' cy='14' r='3' fill='#00f0ff' />
      <circle cx='34' cy='34' r='3' fill='#0099ff' />
    </svg>
  )
}
