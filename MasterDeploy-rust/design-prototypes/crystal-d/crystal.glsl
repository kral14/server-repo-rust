precision highp float;
uniform sampler2D shape;
uniform bool stageSuccess;
uniform float clockTime,fill,idle,day,fail,pulse,pixel,kick,fade;
varying vec2 point;
#define T clockTime
#define sat(a) clamp(a,0.,1.)
const vec3 sky=vec3(.20,.77,1.);
const vec3 white=vec3(.91,.99,1.);
const vec3 blue=vec3(.05,.38,1.);
float sq(float x){return x*x;}
float glow(float d,float width){return exp(-abs(d)/width);}
float line(float d,float w){return 1.-smoothstep(w*.3,w*.8+pixel*.75,abs(d));}
float cover(float v){return smoothstep(-pixel*.6,pixel*.6,v);}
vec3 sdf(vec2 p){
 vec2 q=p*vec2(1.,-1.);
 return texture2D(shape,clamp(q/88.+.5,.001,.999)).rgb;
}
float hash(vec2 p){vec3 q=fract(p.xyx*vec3(.1031,.103,.0973));q+=dot(q,q.yzx+33.33);return fract((q.x+q.y)*q.z);}
float bubbles(vec2 p,float seed){
 p.x+=sin(p.y*.22+T*.9)*.38;
 p.y-=T*(1.8+seed);
 vec2 cell=floor(p/5.);
 vec2 local=mod(p,5.)-2.5;
 float n=hash(cell+seed);
 vec2 a=local-vec2(n-.5,hash(cell.yx+seed+5.)-.5)*3.5;
 float r=.048+pow(n,6.)*.22;
 float d=length(a);
 return (line(d-r,.048)*.58+glow(length(a-vec2(-.06,.065)),r)*.62)*(.56+.44*sin(4.*n+T*.6))*smoothstep(.19,.85,n);
}
vec3 paint(vec3 c){
 return mix(c,vec3(c.b*.99+c.r*.1,c.g*.33+c.r*.55,c.r*.5+c.g*.24+c.b*.12),fail);
}
// The light strips are reflected by a rounded extruded rim. Its inner bevel faces the water.
vec3 edge(vec2 p,vec2 normal,float d){
 float bevel=1.-sat(d/2.3);
 vec3 N=normalize(vec3(normal*sqrt(max(0.,1.-sq(1.-bevel))),1.-bevel));
 vec3 ray=reflect(vec3(0.,0.,-1.),N);
 float x=p.x*.046+p.y*.026;
 float strip=glow(ray.x+.48*ray.y+.37+x*.34,.14);
 float side=glow(ray.y-.22*ray.x-.32,.08);
 float light=sat(dot(normal,vec2(-.52,.85)));
 float base=.2+.8*pow(.5+.5*sin(x*5.4+normal.x*2.-normal.y*1.7),3.);
 float bands=strip*.5+side*.34+light*.31;
 vec3 lit=mix(vec3(.02,.12,.32),vec3(.24,.69,1.),base)+bands*white;
 vec3 col=lit*glow(d,.72)*1.16;
 col+=sky*glow(d-1.28,.4)*(.38+base*.42);
 col+=white*line(d-.14,.10)*(.65+base*.75);
 col+=white*line(d-.47,.07)*(.32+light*.54+strip);
 col+=mix(blue,white,base)*line(d-1.28,.095)*(.5+light*.37+side*.58);
 col+=white*bands*glow(d-.78,.24);
 col+=sky*glow(d-1.85,.64)*(.08+.18*strip);
 return col;
}
float surface(float x,float t){
 return sin(x*.172+t*1.75)*1.18+sin(.32*x-t*1.3)*.48+sin(.098*x-t*2.2)*.5;
}
vec3 water(vec2 p,float d,vec2 nor,vec3 crystal){
 float f=fill;
 float amp=smoothstep(.0,.06,f)*(1.-smoothstep(.94,1.,f));
 vec2 uv=p+nor*(glow(d-1.5,1.1)*1.33+.18*sin(.6*d));
 float level=mix(-30.,30.,f);
 float top=level+surface(uv.x,T)*amp;
 float h=top-uv.y+.75*glow(d-1.4,.92);
 float back=level-uv.y+amp*(1.3+surface(uv.x+4.,T+.84)*.91);
 float fluid=smoothstep(1.04,1.42,d)*smoothstep(.0,.008,f)*(1.-idle)*(1.-smoothstep(0.,1.,fade));
 if(f>=.999) {h+=5.;back+=5.;}
 float flux=sin(.14*uv.x+.14*uv.y+.95*T)+cos(.28*uv.x-.14*uv.y+1.2*T);
 float ripple=.5+.5*cos(.26*p.y+flux*1.6+T);
 float caustic=pow(ripple,6.)*(.18+glow(d-2.,1.65));
 float deep=sat(max(h,0.)*.075);
 vec3 body=mix(vec3(0.,.65,1.),vec3(.015,.20,.90),deep);
 body=mix(body,vec3(.015,.10,.63),sat(-p.y*.032)*.55);
 body+=vec3(.0,.14,.1)*(.5+flux*.24);
 body+=sky*(caustic*.27+glow(d-1.47,1.65)*.48);
 body+=sky*glow(h,.9)*.72+white*line(h,.105)*.96;
 body+=vec3(.09,.6,.91)*glow(h-1.,1.95)*.28;
 body+=white*(bubbles(uv,1.6)+bubbles(uv*.74+3.,.3))*.76;
 body+=sky*glow(h-1.5,.4)*ripple*.55;
 vec3 rear=mix(vec3(.01,.32,.86),sky,.5+flux*.17)+white*line(back,.08)*.55;
 crystal=mix(crystal,rear,fluid*cover(back)*.78);
 return mix(crystal,body,fluid*cover(h));
}
vec3 glass(vec2 p,float d,float flap,vec2 n){
 float a=p.x*.7+p.y*.84;
 float b=p.x*.42-p.y*.83;
 float fold=smoothstep(-.2,.33,flap)*smoothstep(1.,2.,d);
 float horizon=sat(.45+p.y*.013-p.x*.005);
 vec3 c=mix(vec3(.022,.074,.182),vec3(.079,.225,.417),horizon);
 c=mix(c,vec3(.49,.70,.86)-.12*horizon,day);
 c+=sky*(.035+glow(d-1.4,3.5)*.08+fold*.075);
 c+=vec3(.02,.11,.22)*glow(d-2.,1.1);
 float iridescence=.5+.5*cos(.18*a+.21*d);
 c+=vec3(.034,.035,.14)*iridescence;
 float path=p.x<0. ? sign(p.y)*(36.12-p.x):23.*atan(p.y,p.x);
 float wave=62.*sin(T*1.52);

 float trail=path-wave+1.75*sin(length(p)*.63+T*2.2)+.65*cos(p.y*1.3+T*1.8);
 c=mix(c,c*.64+vec3(.01,.16,.38),idle);
 c+=idle*(sky*glow(trail,7.5)*.84+white*glow(trail,.46)*.88+blue*glow(trail+2.3,1.5)*.61);
 c+=idle*sky*glow(trail+2.4+sin(p.x*.5+T),.22)*.62;
 c=water(p,d,n,c);
 float wide=smoothstep(-12.,2.,a)*(1.-smoothstep(2.,3.,a));
 float studio=glow(a-17.,3.)*.10+wide*.085+glow(b+26.,2.)*.15;
 c+=white*(studio+.17*glow(a+29.,.82)+.17*glow(a-20.,.67))*smoothstep(.7,3.,d);
 c+=sky*glow(d-2.2,.4)*(.23+.22*iridescence);
 c+=white*line(d-2.32,.052)*(.14+.38*iridescence);
 float trim=1.-smoothstep(.05,1.76,d);
 c*=1.-.77*trim;
 c+=edge(p,n,d)*(.72-.2*day);
 c+=white*glow(d-.66,.21)*pow(sat(.5+.5*cos(a*.44+sin(T*.82)*.7)),8.)*.93;
 c+=vec3(.44,.75,1.)*glow(d-1.9,.18)*glow(p.x+p.y+24.,4.);
 c*=1.-.3*day*glow(d-.15,.23);
 // Highlight the short seam of the folded upper stroke.
 float seam=glow(flap,.26)*smoothstep(.28,1.7,d);
 c*=1.-.5*seam;
 c+=seam*sky+white*line(flap-.18,.08)*smoothstep(.6,1.6,d)*.6;
 c+=white*fold*.03;
 float success=step(0.,pulse)*glow(a+38.-pulse*65.,5.);
 c+=white*success+vec3(.0,.36,.12)*step(0.,pulse)*glow(pulse-.7,.72);
 return paint(c);
}
vec2 grad(vec2 p,int chan){
 const vec2 e=vec2(.34,0.);
 vec2 v=vec2(sdf(p-e.xy)[chan]-sdf(p+e.xy)[chan],sdf(p-e.yx)[chan]-sdf(p+e.yx)[chan]);
 return v/max(.0001,length(v));
}
vec3 pilot(vec2 p,float d){
 vec2 n=grad(p,2);
 float angle=p.x*.84+p.y*.68;
 float chrome=.53+.42*cos(.34*angle+.33*sin(T))+.14*sin(.82*angle);
 float spec=glow(angle+7.+sin(T*1.33)*4.,.94);
 vec3 face=mix(vec3(.35,.63,.91),vec3(.98,1.,1.),sat(chrome));
 face+=vec3(.23,.24,.26)*spec;
 float rim=sat(dot(n,normalize(vec2(-.27,.95))));
 vec3 bevel=mix(vec3(.025,.29,.74),vec3(.85,.99,1.),rim*.76+.24*chrome);
 vec3 c=mix(bevel,face,smoothstep(.55,.84,d));
 c+=white*(.72*line(d-.73,.067)+.78*line(d-.16,.075));
 c+=sky*glow(d-.64,.46)*.16;c*=1.-day*.38*glow(d,.48);
 return mix(c,c*vec3(1.,.82,.84),fail);
}
// Each pass has a short thrust phase and a longer glide. The vertical velocity
// sets the pitch, while the bank changes the projected height of the wings.
vec4 flight(float t){
 float phase=t*1.52;
 float thrust=tanh(1.72*sin(phase)-.60*cos(2.*phase)+.26);
 float climb=sin(phase*2.+.25);
 float y=2.55*climb+.60*sin(phase-.8);
 float pitch=.225*cos(phase*2.+.25)+.04*cos(phase-.8);
 return vec4(4.95*thrust-.6,y,pitch,.93+.052*thrust);
}
float bank(float t){
 return .48*sin(3.04*t-.46)+.16*sin(1.52*t);
}
// Trails are sampled at the earlier position of each engine.
vec2 exhaust(vec2 p,float wing,vec2 source,float power,float motion){
 float x=source.x-p.x;
 if(x<-.45 || x>29.)return vec2(0.);
 float age=max(0.,x)/(44.+power*22.);
 float t=T-age;
 vec4 prev=flight(t);
 float radius=mix(1.,prev.w,motion);
 float pitch=prev.z*motion;
 float height=wing*8.92*cos(bank(t)*motion);
 float oldY=prev.y*motion+radius*(height*cos(pitch)-9.*sin(pitch));
 float curve=mix(source.y,oldY,smoothstep(0.,4.,x));
 float axis=curve-min(x,3.)*motion*prev.z*(1.-smoothstep(.0,8.,x));
 axis+=motion*age*.37*sin(18.*t+wing);
 float y=p.y-axis;
 float envelope=smoothstep(-.45,.02,x)*(1.-smoothstep(0.,12.+16.*power,x));
 float width=(.42+.31*power)*(.28+.72*envelope);
 float plume=glow(y,width*2.5)*envelope;
 float core=glow(y,width*.45)*envelope;
 float shock=.84+.16*cos(2.7*x+T*23.);
 return vec2(plume,core*shock)*(.44+power*.77);
}
void main(){
 vec2 p=point;
 float motion=pulse<0.?1.:sat(exp(-3.4*pulse)+smoothstep(0.,1.,fade));
 motion*=mix(1.,.18+.82*kick,fail);
 vec4 pose=flight(T);
 vec2 travel=pose.xy*motion;
 travel.x+=kick*.66*sin(T*97.);
 float angle=pose.z*motion;
 float roll=bank(T)*motion;
 float scale=mix(1.,pose.w,motion);
 vec2 pivot=vec2(-5.,0.);
 vec2 center=pivot+travel;
 mat2 turn=mat2(cos(angle),sin(angle),-sin(angle),cos(angle));
 vec2 q=(p-center)*turn/scale;
 q.y/=cos(roll);
 q+=pivot;
 vec3 dist=sdf(p);
 float d=dist.r;
 float z=sdf(q).b;
 float farEdge=sdf(p-vec2(.48,-.94)).r;
 float behind=sdf(q-vec2(.20,-.84+sin(roll)*1.45)).b;
 float aura=glow(d,2.2)*.29+glow(d,6.)*.11+glow(z,2.6)*.42+glow(z,5.)*.12;
 float boost=motion*(.22+.78*smoothstep(-.04,1.65,flight(T+.09).x-flight(T-.09).x));
 vec2 trail=vec2(0.);
 for(int j=0;j<2;j++){
   float wing=j==1?1.:-1.;
   vec2 source=center+turn*vec2(-9.,wing*8.92*cos(roll))*scale;
   trail+=exhaust(p,wing,source,boost,motion);
   trail+=vec2(.62,.78)*glow(length(p-source),.78)*(.55+boost);
 }
 // Fast pin lights move to the left across the otherwise fixed glass opening.
 float speed=0.;
 if(p.x<11. && abs(p.y)<13.5){
   float lane=floor(p.y/1.45);
   float seed=hash(vec2(lane,5.2));
   float u=fract((p.x+T*(36.+seed*30.))/45.+seed)*45.;
   float h=abs(mod(p.y,1.45)-.32-.75*hash(vec2(lane,2.)));
   speed=glow(h,.10)*glow(u,1.2+boost*3.)*smoothstep(0.,.21,u);
   speed*=smoothstep(-36.,-23.,p.x)*(1.-smoothstep(3.,11.,p.x))*motion;
 }
 float gate=1.-smoothstep(-2.5,-.3,d);
 trail*=gate*(1.-smoothstep(34.,43.,abs(p.x)));
 vec3 col=paint(mix(vec3(.018,.32,1.),sky,day));
 float alpha=aura*(1.-.54*day)*(1.-smoothstep(32.,44.,max(abs(p.x),abs(p.y))));
 float side=cover(farEdge);
 if(side>.0){
    col=mix(col,paint(vec3(.025,.20,.49)+sky*glow(farEdge-.2,.3)),side);
    alpha=mix(alpha,.98,side);
 }
 if(d>-pixel){
   vec3 g=glass(p,d,dist.g,grad(p,0));
   col=mix(col,g,cover(d));
   alpha=mix(alpha,1.,cover(d));
 }
 col+=paint(sky)*(trail.x*.75+speed*.54)+white*(trail.y*.92+speed*.37);
 alpha=sat(alpha+trail.x*.76+trail.y+speed*.58*gate);

 col=mix(col,paint(vec3(.04,.31,.72)+sky*glow(behind-.12,.24)*.64),cover(behind));
 alpha=mix(alpha,1.,cover(behind));
 if(z>-pixel){
    col=mix(col,pilot(q,z)+white*boost*.14*glow(q.x+6.,3.),cover(z));alpha=mix(alpha,1.,cover(z));
 }
 // Keep neutral highlights and shift the blue glass to emerald on completed stages.
 if(stageSuccess) col=vec3(col.r,col.b,mix(col.g,col.b,.18));
 gl_FragColor=vec4(col,alpha);
}
