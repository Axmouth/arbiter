<script lang="ts" module>
  export type Camera = 'page' | 'login'
</script>

<script lang="ts">
  import '../theme/board.css'

  let { camera = 'page' }: { camera?: Camera } = $props()
</script>

<!--
  The floor is drawn in a group with the transform matrix(1 .5 -1 .5 tx ty), a 2:1 isometric
  projection, so horizontal and vertical path commands run along the two floor axes.
  Upright shapes (module sides, beams, the cube) are drawn directly in screen space.

  The drawing is shown at its own size, one unit to a pixel, centered on the page (see
  board.css). The top edge of a page's first panel is 136px down, so that is the line the
  top of the drawing is composed against: the first module and the chip straddle it, and
  the one junction near it sits on it. A junction or pad drawn above that line would stand
  alone in the strip under the header.
-->
<div class="scn cam-{camera}" aria-hidden="true">
  <svg viewBox="0 0 1440 1700" preserveAspectRatio="xMidYMin slice">
    <defs>
      <pattern id="board-grid" width="40" height="40" patternUnits="userSpaceOnUse"><path class="gr" d="M40 0H0V40" fill="none" stroke-opacity=".4" stroke-width="1"/></pattern>
      <filter id="board-blur" filterUnits="userSpaceOnUse" x="-640" y="0" width="2720" height="1700"><feGaussianBlur stdDeviation="6"/><feColorMatrix values="1 0 0 0 0 0 1 0 0 0 0 0 1 0 0 0 0 0 2 0"/></filter>
      <linearGradient id="board-beam" gradientUnits="userSpaceOnUse" x1="0" y1="-6" x2="0" y2="-102"><stop offset="0" stop-color="#c29bff" stop-opacity=".9"/><stop offset=".45" stop-color="#8d5cff" stop-opacity=".4"/><stop offset="1" stop-color="#8d5cff" stop-opacity="0"/></linearGradient>
      <linearGradient id="board-beamline" gradientUnits="userSpaceOnUse" x1="0" y1="-6" x2="0" y2="-102"><stop offset="0" stop-color="#efe6ff" stop-opacity=".95"/><stop offset="1" stop-color="#efe6ff" stop-opacity="0"/></linearGradient>
      <linearGradient id="board-cube" gradientUnits="userSpaceOnUse" x1="0" y1="4" x2="0" y2="-134"><stop offset="0" stop-color="#9a68ff" stop-opacity=".9"/><stop offset="1" stop-color="#c9a8ff" stop-opacity=".4"/></linearGradient>
      <radialGradient id="board-pool"><stop offset="0" stop-color="#a070ff" stop-opacity=".55"/><stop offset="1" stop-color="#a070ff" stop-opacity="0"/></radialGradient>
      <radialGradient id="board-coreglow"><stop offset="0" stop-color="#ffffff" stop-opacity=".9"/><stop offset="1" stop-color="#c9a8ff" stop-opacity="0"/></radialGradient>
      <clipPath id="board-chan"><rect x="-54" y="-54" width="108" height="108" transform="matrix(1 .5 -1 .5 0 -36)"/></clipPath>
      <clipPath id="board-well"><rect x="-32" y="-32" width="64" height="64" transform="matrix(1 .5 -1 .5 0 -36)"/></clipPath>

      <g id="board-wires" transform="matrix(1 .5 -1 .5 1010 230)" fill="none" stroke-linecap="round">
        <path class="bus k1" d="M-2500 -28H-64M-28 2500V64"/>
        <path class="bus k3" d="M-2500 -14H-64M-14 2500V64M64 -14H2500M-14 -64V-2500"/>
        <path class="bus k5" d="M-2500 0H-64M0 2500V64M64 0H2500M0 -64V-2500"/>
        <path class="bus k6" d="M-2500 14H-64M14 2500V64M64 14H2500M14 -64V-2500"/>
        <path class="bus k8" d="M-2500 28H-64M28 2500V64"/>
        <path class="bus k2" d="M786 -2500V2500M-2500 886H2500"/>
        <path class="bus k5" d="M800 -2500V2500M-2500 900H2500"/>
        <path class="bus k7" d="M814 -2500V2500M-2500 914H2500"/>
        <path class="w k1" d="M110 220H28"/>
        <path class="w k7" d="M140 190V62Q140 50 128 50H64"/>
        <path class="w k4" d="M140 430V250"/>
        <path class="w k1" d="M110 460H28"/>
        <path class="w k2" d="M380 210V14"/>
        <path class="w k7" d="M380 270V388Q380 400 368 400H140"/>
        <path class="w k6" d="M180 -130V-14"/>
        <path class="w k8" d="M-300 170V112Q-300 100 -288 100H-228Q-216 100 -216 88V28"/>
        <path class="w k1" d="M-170 620H-28"/>
        <path class="w k4" d="M530 700H786"/>
        <path class="w k6" d="M500 670V14"/>
        <path class="w k7" d="M120 950V914"/>
        <path class="w k3" d="M750 520H786"/>
        <path class="w k7" d="M420 1130V914"/>
        <path class="w k7" d="M900 1010V914"/>
        <path class="w k2" d="M1100 790V886"/>
        <path class="w k3" d="M730 1500H786"/>
        <path class="w k7" d="M1300 1270V914"/>
        <path class="w k6" d="M1000 1670V914"/>
        <path class="w k7" d="M1560 1210V914"/>
      </g>

      <g id="board-mod">
        <ellipse cx="0" cy="6" rx="78" ry="38" fill="url(#board-pool)"/>
        <path class="mL" d="M-48 -22L0 2V24L-48 0Z"/>
        <path class="mR" d="M48 -22L0 2V24L48 0Z"/>
        <path class="mT" d="M0 -46L48 -22L0 2L-48 -22Z"/>
        <path class="mE" d="M0 -38L32 -22L0 -6L-32 -22Z"/>
        <g class="bm">
          <path class="bL" d="M-32 -22L0 -6V-86L-32 -102Z"/>
          <path class="bR" d="M0 -6L32 -22V-102L0 -86Z"/>
          <path class="bEdge" d="M-32 -22V-102M0 -6V-86M32 -22V-102"/>
        </g>
      </g>
    </defs>

    <g transform="matrix(1 .5 -1 .5 1010 230)"><rect x="-3000" y="-3000" width="6000" height="6000" fill="url(#board-grid)"/></g>
    <ellipse cx="1010" cy="230" rx="380" ry="190" fill="url(#board-pool)" opacity=".5"/>
    <g filter="url(#board-blur)" opacity=".85"><use href="#board-wires"/></g>
    <use href="#board-wires"/>

    <g transform="matrix(1 .5 -1 .5 1010 230)">
      <path class="pl" pathLength="100" d="M-2500 0H-64"/>
      <path class="pl d3" pathLength="100" d="M14 2500V64"/>
      <path class="pl d2" pathLength="100" d="M800 2500V-2500"/>
      <g class="pad">
        <circle cx="110" cy="220" r="5.5"/><circle cx="140" cy="190" r="5.5"/><circle cx="140" cy="250" r="5.5"/><circle cx="140" cy="430" r="5.5"/><circle cx="110" cy="460" r="5.5"/><circle cx="380" cy="210" r="5.5"/><circle cx="380" cy="270" r="5.5"/><circle cx="180" cy="-130" r="5.5"/><circle cx="-300" cy="170" r="5.5"/><circle cx="-170" cy="620" r="5.5"/><circle cx="530" cy="700" r="5.5"/><circle cx="500" cy="670" r="5.5"/><circle cx="120" cy="950" r="5.5"/><circle cx="750" cy="520" r="5.5"/><circle cx="420" cy="1130" r="5.5"/><circle cx="900" cy="1010" r="5.5"/><circle cx="1100" cy="790" r="5.5"/><circle cx="730" cy="1500" r="5.5"/><circle cx="1300" cy="1270" r="5.5"/><circle cx="1000" cy="1670" r="5.5"/><circle cx="1560" cy="1210" r="5.5"/>
      </g>
      <g class="jt">
        <circle cx="28" cy="220" r="4.5"/><circle cx="28" cy="460" r="4.5"/><circle cx="380" cy="14" r="4.5"/><circle cx="140" cy="400" r="4.5"/><circle cx="180" cy="-14" r="4.5"/><circle cx="-216" cy="28" r="4.5"/><circle cx="-28" cy="620" r="4.5"/><circle cx="786" cy="700" r="4.5"/><circle cx="500" cy="14" r="4.5"/><circle cx="120" cy="914" r="4.5"/><circle cx="786" cy="520" r="4.5"/><circle cx="420" cy="914" r="4.5"/><circle cx="900" cy="914" r="4.5"/><circle cx="1100" cy="886" r="4.5"/><circle cx="786" cy="1500" r="4.5"/><circle cx="1300" cy="914" r="4.5"/><circle cx="1000" cy="914" r="4.5"/><circle cx="1560" cy="914" r="4.5"/>
      </g>
    </g>

    <use href="#board-mod" x="510" y="180"/>

    <!-- Central chip: outer rim, a recessed channel, an inner rim, and a well holding the cube. -->
    <g transform="translate(1010 230)">
      <path class="mL" d="M-128 -36L0 28V64L-128 0Z"/>
      <path class="mR" d="M128 -36L0 28V64L128 0Z"/>
      <path class="ld" d="M-92 18V-18M-78 25V-11M-64 32V-4M-50 39V3M-36 46V10"/>
      <path class="ld" d="M78 25V-11M64 32V-4M50 39V3M14 57V21"/>
      <g transform="matrix(1 .5 -1 .5 0 -36)"><rect class="mT2" x="-64" y="-64" width="128" height="128"/><rect class="wA" x="-54" y="-54" width="108" height="108"/></g>
      <g clip-path="url(#board-chan)"><path class="wB" d="M0 -90L108 -36V-22L0 -76Z"/><g transform="matrix(1 .5 -1 .5 0 -22)"><rect class="mF" x="-54" y="-54" width="108" height="108"/></g></g>
      <path class="mL" d="M-80 -36L0 4V18L-80 -22Z"/>
      <path class="mR" d="M80 -36L0 4V18L80 -22Z"/>
      <g transform="matrix(1 .5 -1 .5 0 -36)"><rect class="mT2" x="-40" y="-40" width="80" height="80"/><rect class="wA" x="-32" y="-32" width="64" height="64"/></g>
      <g clip-path="url(#board-well)"><path class="wB" d="M0 -68L64 -36V-22L0 -54Z"/><g transform="matrix(1 .5 -1 .5 0 -22)"><rect class="mE" x="-32" y="-32" width="64" height="64"/></g></g>
      <g class="bm">
        <path class="cB" d="M0 -48V-134M0 -48L-52 -22M0 -48L52 -22"/>
        <path class="cL" d="M-52 -22L0 4V-82L-52 -108Z"/>
        <path class="cR" d="M0 4L52 -22V-108L0 -82Z"/>
        <path class="cT" d="M0 -134L52 -108L0 -82L-52 -108Z"/>
      </g>
      <ellipse cx="0" cy="-66" rx="34" ry="34" fill="url(#board-coreglow)" opacity=".7"/>
      <path class="core" d="M0 -84L16 -66L0 -48L-16 -66Z"/>
      <path class="cE" d="M-52 -22L0 4L52 -22V-108L0 -134L-52 -108ZM-52 -108L0 -82L52 -108M0 -82V4"/>
      <path class="mT2" d="M-80 -36L0 4L80 -36L64 -36L0 -4L-64 -36Z"/>
      <g transform="matrix(1 .5 -1 .5 0 -36)" class="pin">
        <circle cx="-28" cy="59" r="3.8"/><circle cx="-14" cy="59" r="3.8"/><circle cx="0" cy="59" r="3.8"/><circle cx="14" cy="59" r="3.8"/><circle cx="28" cy="59" r="3.8"/>
        <circle cx="-59" cy="-28" r="3.8"/><circle cx="-59" cy="-14" r="3.8"/><circle cx="-59" cy="0" r="3.8"/><circle cx="-59" cy="14" r="3.8"/><circle cx="-59" cy="28" r="3.8"/>
        <circle cx="59" cy="-14" r="3.8"/><circle cx="59" cy="0" r="3.8"/><circle cx="59" cy="14" r="3.8"/><circle cx="59" cy="50" r="3.8"/>
        <circle cx="-14" cy="-59" r="3.8"/><circle cx="0" cy="-59" r="3.8"/><circle cx="14" cy="-59" r="3.8"/>
      </g>
    </g>

    <use href="#board-mod" x="1350" y="240"/>
    <use href="#board-mod" x="930" y="410"/>
    <use href="#board-mod" x="190" y="440"/>
    <use href="#board-mod" x="690" y="530"/>
    <use href="#board-mod" x="1150" y="540"/>
    <use href="#board-mod" x="150" y="780"/>
    <use href="#board-mod" x="810" y="830"/>
    <use href="#board-mod" x="1210" y="850"/>
    <use href="#board-mod" x="270" y="1020"/>
    <use href="#board-mod" x="1350" y="1160"/>
    <use href="#board-mod" x="870" y="1200"/>
    <use href="#board-mod" x="210" y="1330"/>
    <use href="#board-mod" x="1010" y="1530"/>
    <use href="#board-mod" x="310" y="1580"/>
    <use href="#board-mod" x="1330" y="1630"/>
  </svg>
</div>
<div class="shade" aria-hidden="true"></div>
